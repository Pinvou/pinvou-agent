import { trayLabels } from './tray/ja.js';
// 日本語 UI 辞書。ensureLanguage("ja") で遅延ロード。en をスプレッドで併合し、
// ja 固有キーで上書きする(zh の全キーとの整合は tests/ui_language_coverage.test.mjs
// の parity アサーションが強制)。
// i18n.js 集約 shim と Node 契約テスト(ui_language_coverage)は三言語を静的 import。分割はブラウザー chunk のみに影響。

/* eslint-disable sonarjs/no-nested-template-literals, sonarjs/no-unenclosed-multiline-block, sonarjs/no-hardcoded-secrets -- compact i18n dictionary: nested templates mirror the copy structure one-to-one; credential field names are false-positive secrets */
import { dictEn } from './en.js';
import { browserJa } from './browser.js';
import { MEMORY_REFUSAL_COPY } from '../memory-refusal.mjs';

const conversationJa = {
  completed:'完了', failed:'失敗', interrupted:'中断', cancelled:'キャンセル済み', limitReached:'上限に到達', processing:'処理中', processingActive:'処理中',
  waitingPermission:'権限の承認待ち', waitingInput:'入力待ち', waitingInputShort:'入力待ち',
  goLatest:label=>`${label}。最新メッセージへ移動`,
  elapsed:milliseconds=>{ const seconds=Math.max(0,Math.floor(milliseconds/1000)); if(seconds<60)return `${seconds}秒`; const minutes=Math.floor(seconds/60); const remaining=seconds%60; return remaining?`${minutes}分${remaining}秒`:`${minutes}分`; },
  segments:count=>`${count} 件`, running:'実行中', executionFailed:'実行失敗', executionFinished:'実行完了',
  command:'コマンド', workingDirectory:'作業ディレクトリ', output:'出力', webContent:'Web コンテンツ', iwencaiNews:'iWenCai ニュース', webSearch:'Web 検索', search:'検索', textContent:'テキスト', webPage:'Web ページ', shellCommand:'ターミナルコマンド',
  results:count=>`${count} 件の結果`, recognizedResults:count=>`${count} 件の結果を検出`, returnedResults:'結果を取得しました', inProgress:'進行中',
  searchCompacted:'検索結果は Agent に渡されました。圧縮結果から安定して抽出できる項目はありません。',
  resultSummaryOnly:'コンテキスト量を抑えるため、認識できた結果の概要のみ表示します。', collapseRaw:'生データを閉じる', viewRaw:'生データを表示', rawData:'生データ',
  requestFailed:'リクエスト失敗', returned:'取得済み', contentTruncated:'内容を切り詰めました', contentPreview:'内容のプレビュー',
  responseTruncated:'応答が取得上限を超えたため、Agent は切り詰めた内容を使用しました。',
  fileChange:'ファイル変更', tool:'ツール', arguments:'引数', result:'結果', executing:'実行中', executionSteps:'実行手順',
  items:count=>`${count} 件`, failedItems:count=>`${count} 件失敗`, thinking:'思考中', thoughtCompleted:'思考完了', plan:'実行計画',
  permissionRequest:agent=>`${agent} が権限を要求しています`, protectedOperation:'保護された操作を実行', operationArguments:'操作引数',
  allowOnce:'今回のみ許可', allowSession:'このセッションで許可', reject:'拒否', handled:'処理済み', expired:'このリクエストは期限切れです',
  usage:(input,output)=>`入力 ${input} · 出力 ${output}`, contextUsage:(used,size)=>`コンテキスト ${used} / ${size}`,
  attachment:'添付ファイル', operations:(count,failedCount)=>`${count} 件実行${failedCount?` · ${failedCount} 件失敗`:''}`, copyReply:'返信をコピー', copyReplySuccess:'コピーしました', copyReplyFailed:'コピーに失敗しました',
  exportReply:'エクスポート', exportReplyTitle:'返信をエクスポート', exportMarkdown:'Markdown 文書', exportMarkdownHint:'既定。元の書式を保持', exportHtml:'HTML 文書', exportHtmlHint:'ブラウザーでの閲覧に最適', exportSuccess:'エクスポートしました', exportFailed:'エクスポートに失敗しました', exportTooLarge:'返信がエクスポートのサイズ上限を超えています',
  shareReply:'共有', shareReplyTitle:'返信を共有', shareSystem:'システム共有', shareSystemHint:'インストール済みの通信アプリを選択', shareApps:'内容をコピーしてアプリを開く', shareSuccess:'共有しました', shareCopiedOpen:app=>`内容をコピーし、${app}を開きました。貼り付けて送信してください`, shareCopiedWeb:app=>`内容をコピーしました。${app}を開いて貼り付けてください`, shareFailed:'共有に失敗しました', shareUnavailable:'システム共有を利用できないため、内容をコピーしました', shareTargets:{wechat:'WeChat',wecom:'WeCom',feishu:'Feishu',dingtalk:'DingTalk',qq:'QQ'},
  technicalDetails:'技術詳細',
};

const codexJa = {
  unknownDirectory:'不明なディレクトリ', temporaryWorkspace:'一時ワークスペース', projectMissing:'元のプロジェクトディレクトリが存在しません',
  applyingConfig:'設定を適用中…', stop:'停止', workspace:'ワークスペース', workspaceTitle:'Agent ワークスペースのファイルと変更を表示',
  branches:'ブランチ', branchTooltip:'Git ブランチの表示と切り替え',
  branchSwitchDirtyConfirm:(branch, count)=>`ワークスペースに ${count} 件の未コミットの変更があります。「${branch}」への切り替え方法を選択してください：`,
  branchSwitchCancel:'キャンセル',
  branchSwitchCarry:'変更を持って切り替え', branchSwitchCarryHint:'変更をワークスペースごと新しいブランチに引き継ぎます。競合時は切り替えが失敗し、変更はそのまま保持されます',
  branchSwitchStash:'Stash して切り替え', branchSwitchStashHint:'変更を先に stash（git stash -u）し、切り替え後に自動復元します。復元が競合した場合 stash は保持されます',
  branchSwitchCommit:'コミットして切り替え', branchSwitchCommitHint:'すべての変更（未追跡ファイルを含む）を現在のブランチにコミットしてから切り替えます',
  branchSwitchCommitPlaceholder:'コミットメッセージ（必須）',
  branchSwitchCommitPrompt:(branch)=>`すべての未コミットの変更を現在のブランチにコミットしてから、「${branch}」に切り替えます：`,
  branchSwitchBusyError:'Agent が実行中です。現在のタスクが完了してからブランチを切り替えてください',
  modePersistFailed:'モードは反映されましたが未保存です——再起動後は保存できた部分が維持されます: ',
  modeAskPersistFailed:'モードは有効になりましたが、「ガードレール命中時に確認」の設定の保存に失敗しました: ',
  modeSyncFailedEffective:'モードは有効になりましたが、エンジンとの即時同期に失敗しました。再度切り替えると修復できます: ',
  recreatePrefix:'元のプロジェクトディレクトリが存在しません。', recreate:'セッションを再作成',
  welcomeTitle:'コード Agent でコーディングタスクを処理',
  activeHint:'ツール呼び出し、思考、計画、権限リクエストは ACP 本来の意味で表示され、Pinvou の作業セッションメッセージとは分離されます。',
  nativeActiveHint:'ツール呼び出し、思考、選択確認は Pinvou Engine の意味で表示され、作業セッションと同じエンジン経路を共有します。',
  draftHint:'入力すると一時セッションを作成できます。入力欄の左下からプロジェクトディレクトリを選ぶこともできます。',
  nativeDraftHint:'入力すると一時セッションを作成できます。入力欄の左下からプロジェクトディレクトリを選ぶと、Pinvou がその中で直接作業します。',
  attentionLatest:'処理が必要なリクエストがあります。最新へ移動', latest:'最新へ移動', removeReference:path=>`ワークスペース参照 ${path} を削除`,
  model:'モデル', permissionMode:'権限モード', sessionModeTitle:'ACP Agent が報告したセッションモード',
  relayNoModelHint:'現在の中継プロバイダーにモデルが設定されていません。公式モデルは中継では使えないため、先に設定でこのプロバイダーにモデルを入力してください。',
  configLabels:{ mode:'権限モード', collaboration_mode:'共同作業モード', model:'モデル', reasoning_effort:'推論強度', 'fast-mode':'高速モード' },
  agentCommands:'Agent コマンド',
  placeholder:'コード Agent にコード編集、コマンド実行、リポジトリ説明を依頼…', temporarySession:'一時セッション', untitledSession:'無題のコードセッション',
  chooseProject:'プロジェクトディレクトリを選択', chooseProjectDesc:'Agent が実際のプロジェクトで直接作業します',
  temporarySessionDesc:'Pinvou が管理する隔離ディレクトリを使用', recentProjects:'最近のプロジェクト',
  nativeBlockedNotice:'危険なコマンドをブロックしました（未実行）',
  rewindChip:n=>n>0?`ターン ${n} まで巻き戻す`:'ターン 1 の前まで巻き戻す',
  rewindChipConversationOnly:n=>n>0?`会話のみターン ${n} まで巻き戻す`:'会話のみクリア',
  rewindDialogTitle:'巻き戻しの確認',
  rewindChangesToUndo:'取り消されるコード変更', rewindConversationLabel:'会話',
  rewindConversationTarget:n=>n>0?`会話はターン ${n} の末尾で打ち切られ、それ以降は削除されます`:'会話がすべてクリアされます',
  rewindConversationOnlyNote:'このターンのコードスナップショットは利用できません。会話のみ巻き戻し、コードは変更されません。',
  rewindPreRestoreNote:'現在のコード状態は先にロールバックポイントとして自動保存されるため、あとから取り消して元に戻せます。',
  rewindNoChanges:'この地点以降のファイル変更はありません',
  rewindAdded:count=>`追加 ${count}`, rewindModified:count=>`変更 ${count}`, rewindDeleted:count=>`削除 ${count}`, rewindOther:count=>`その他 ${count}`,
  rewindStatus:{added:'追加',modified:'変更',deleted:'削除',renamed:'名前変更',copied:'コピー',gitlink:'ネストされたリポジトリ（巻き戻し対象外）',other:'その他'},
  rewindMoreFiles:count=>`ほか ${count} 件のファイル`,
  rewindLoading:'変更を読み込み中…', rewindPreviewFailed:'変更プレビューの読み込みに失敗しました',
  rewindConfirm:'巻き戻す', rewindCancel:'キャンセル', rewindBusy:'巻き戻し中…',
  rewindInFlightBusy:'別のセッションで巻き戻し/取り消しが進行中です。完了を待ってから操作してください。',
  rewindRetryReload:'再読み込みを再試行', rewindReloadRetryNote:'操作は適用されましたが、セッションの再読み込みに失敗しました。再試行はセッションの再読み込みのみを行い、操作を繰り返しません。',
  rewindNoticeRestored:n=>n>0?`ターン ${n} の末尾まで巻き戻しました：コードと会話が復元されました。巻き戻し前のコード状態はロールバックポイントとして自動保存済みです。あとから巻き戻しを取り消せます。`:'ターン 1 の前まで巻き戻しました：コードと会話が復元されました。巻き戻し前のコード状態はロールバックポイントとして自動保存済みです。あとから巻き戻しを取り消せます。',
  rewindNoticeDegraded:'会話を巻き戻しました。その地点のコードスナップショットは利用不可（削除された可能性）のため、コードは変更されていません。',
  rewindNoticeConversationOnly:'会話を巻き戻しました。コードは変更されていません。',
  rewindNoticeCompaction:'注意：このセッションでは会話の圧縮が行われたため、巻き戻し後もモデルのコンテキストに以前の要約が残っている可能性があります。',
  rewindUndo:'巻き戻しを取り消す', rewindUndoTitle:'巻き戻し取消しの確認',
  rewindUndoBody:n=>`コードを巻き戻し前の状態に復元し、削除された ${n} ターンの会話を復元します。`,
  rewindUndoBodyConversationOnly:n=>`その巻き戻しは会話のみが対象でした（コードは変更されていません）。削除された ${n} ターンの会話を復元し、コードは現在の状態のままにします。`,
  rewindUndoConfirm:'巻き戻しを取り消す', rewindUndoBusy:'取消し中…',
  rewindUndoDone:'巻き戻しを取り消しました：コードと会話が巻き戻し前の状態に復元されました。',
  compactStart:'コンテキストを圧縮中', compactDone:'コンテキストを圧縮しました', compactFail:'コンテキストの圧縮に失敗しました', compactCancel:'コンテキストの圧縮をキャンセルしました',
  nativeToolGateDecision:(tool,decision,reason,risk,agent)=>`権限ゲート: ${tool || 'ツール'} を${decision === 'allowed' ? '許可' : decision === 'denied' ? '拒否' : 'レビュー不能のため拒否'}${agent ? `（エージェント ${agent}）` : ''}${risk ? ` · リスク ${risk}` : ''}${reason ? ` · ${reason}` : ''}`,
  nativeCompactInactive:'セッション Engine はまだ起動していません。メッセージを送信してからコンテキストを圧縮してください',
  nativeUsageTitle:(used,pct)=>`コンテキスト使用量：${used}${pct == null ? '' : `（${pct}%）`}。クリックで今すぐ圧縮し、セッションの記憶領域を空けます`,
  nativeMemory:'メモリ', nativeMemoryTitle:'このセッションで有効なメモリ',
  // ネイティブレーンの Plan 承認カード：状態/失敗文案は bridge BT テーブルと同文。
  nativePlanApproved:'✅ 承認済み', nativePlanDiscarded:'🚪 プランを破棄',
  nativePlanSuperseded:'📜 新しいプランで上書きされました', nativePlanHistorical:'📜 過去のプラン',
  nativePlanAcceptFailed:'⚠️ accept_plan に失敗: ', nativePlanDiscardFailed:'⚠️ discard_plan に失敗: ',
  nativeApprovalDecisionFailed:'⚠️ 承認判断に失敗: ',
  nativeModeSwitchFailed:'⚠️ モード切替に失敗: ',
  // tri-mode 承認カードの終状態 / ガードレール拒否通知（安定 reason キーをフロント側で対応付け）。
  nativeApprovalAllowed:'✅ 許可済み', nativeApprovalAllowedSession:'✅ このセッションでは許可済み', nativeApprovalDenied:'🚫 拒否済み', nativeApprovalCancelled:'✕ キャンセル済み', nativeApprovalShowFullInput:'入力全文を表示',
  nativeApprovalOutcomeUnknown:'⚠️ 結果不明 - セッションでの実際の結果を確認してください',
  nativeGuardrailDenied:'ガードレール拒否', nativeGuardrailDeniedSession:'このセッションで拒否済みの操作です（内容が変われば再度確認）',
  nativeGuardrailDeniedPlan:'Plan モードは読み取り専用のため拒否', nativeGuardrailDeniedAskOff:'ガードレール確認がオフのため直接拒否',
  addAttachment:'添付ファイルを追加', commandsAvailable:'Agent が報告したコマンド', commandsAfterSession:'セッション作成後に Agent コマンドを同期',
  connectedSuffix:'接続済み', notReadySuffix:'は準備できていません',
  notSet:'未設定', choiceTitle:'Agent が選択を求めています', submit:'送信', cancel:'キャンセル', submitted:'送信済み', canceled:'キャンセル済み', inputExpired:'この入力リクエストは期限切れです',
  checking:'ACP Agent を確認中…', bridgeUnavailable:'Codex ACP Bridge を利用できません',
  viewLoading:'コードモードを読み込み中…', viewLoadFailed:'コードモードの読み込みに失敗しました。ネットワーク接続が不安定な可能性があります。', viewRetry:'再試行',
  bridgeRepair:'Pinvou を修復または再インストールしてください。開発環境では npm run prepare:codex-bridge を実行できます。',
  cliMissing:agent=>`${agent} CLI が見つかりません`, cliOutdated:(version,minVersion)=>`古いバージョン ${version} を検出しました（${minVersion} 以上が必要です）`,
  cliUpdateAvailable:(agent,version,latest)=>`${agent} の現在のバージョンは ${version || '不明'}、公式最新版は ${latest || '不明'} です。アップグレードを推奨します`,
  cliUpdateRequired:(agent,version,latest)=>latest?`${agent} の現在のバージョンは ${version || '不明'} です。${latest} へのアップグレードが必要です`:`${agent}${version ? ` ${version}` : ''} は続行する前にアップグレードが必要です`,
  packageManagerUpgradeHint:source=>source==='brew'?'このバージョンは Homebrew でインストールされています。同じパッケージマネージャーでアップグレードするため、二重インストールにはなりません':source==='npm'?'このバージョンは npm でインストールされています。同じパッケージマネージャーでアップグレードするため、二重インストールにはなりません':'対応するパッケージマネージャーでアップグレードします。二重インストールにはなりません',
  upgrade:'アップグレード', declineUpgrade:'今はしない',
  officialScriptHint:agent=>`${agent} の公式インストールスクリプトを実行します（管理者権限は不要）`, confirmInstall:'インストール', installing:'インストール中…',
  manualInstallHint:agent=>`${agent} CLI を手動でインストールし、「再確認」をクリックしてください`, manageAgentOnDesktop:agent=>`対象デスクトップで ${agent} のインストール、更新、または認証を完了してから、ここで再確認してください`,
  waitingAgentLogin:agent=>`${agent} の認証待ち`, agentNotLoggedIn:agent=>`${agent} にログインしていません`,
  finishAgentAuth:agent=>`ブラウザーで ${agent} の認証を完了してください。完了後 Pinvou が自動接続します`,
  agentLoginHint:agent=>`${agent} アカウントで認証`,
  deviceCode:code=>`デバイスコード：${code}`, authorizationCodePlaceholder:'ブラウザーに表示された Claude 認証コードを貼り付け',
  submitAuthorizationCode:'コードを送信', loginRequiredBeforeSend:'メッセージを送信する前に Agent にログインしてください',
  openingAuth:'Agent 認証ページを開いています…',
  reopenAuth:'認証ページを再度開く', waitAuth:'認証待ち…', authorize:'認証ログイン',
  chooseProjectDialog:'プロジェクトディレクトリを選択', addAttachmentDialog:'添付ファイルを追加',
  attachmentsParsing:'添付ファイルを解析中です。しばらくお待ちください', sessionSyncing:'ACP セッション設定を同期中です。しばらくお待ちください',
  operationFailed:'ACP Agent の操作に失敗しました。再試行してください', showRawErrors:true,
  recheck:'再確認', setupRequired:'Agent の準備ができていません',
  setupHints:{ kimi_cli_missing:'先に Kimi Code CLI をインストールしてください', kimi_auth_required:'Kimi アカウントでデバイスコード認証を完了してください', claude_cli_missing:'先に Claude Code CLI をインストールし、claude が PATH にあることを確認してください（macOS の例: brew install --cask claude-code）', claude_auth_required:'Claude アカウントでブラウザー認証を完了するか、ANTHROPIC_API_KEY を設定してください' },
  accountAndService:'アカウントとサービス状態',
  accountAuthorized:'アカウント認証済み', accountNotAuthorized:'アカウント未認証', serviceAbnormal:'サービス異常',
  switchAccount:'アカウントを切り替える', switchAccountAffectsSessions:'新しいアカウントはこの Agent の全セッションに適用されます',
  entitlementUnavailable:agent=>`${agent} の会員特典を利用できません`,
  quotaUnavailable:agent=>`${agent} の利用枠を使い切りました`,
  authorizationExpired:agent=>`${agent} の認証が期限切れです`,
  serviceUnavailable:agent=>`${agent} を一時的に利用できません`,
  accountRecoveryHint:'現在のアカウントは期限切れ、または利用枠不足の可能性があります。アカウントを切り替えても既存のセッションとメッセージは保持されます。',
  serviceRecoveryHint:'サービス状態を再確認してください。問題が続く場合は、後でもう一度試すかアカウントを切り替えてください。',
  errorDetails:'エラー詳細を表示', dismissNotice:'閉じる',
  agentUnresponsive:agent=>`${agent} が応答しなくなっています`,
  agentStderr:agent=>`${agent} が問題を報告しました`,
  agentStallHint:'このターンはまだ新しいイベントがありません。待機を続けるか、「停止」で切り上げられます。',
  agentStallCancelHint:'Agent が応答しない状態が続いたため、自動的に停止を要求しました。終了を待っています。',
  agentStallSettledHint:'Agent が長時間応答しなかったため、このターンは中断として切り上げました。再送信するか、そのまま続けられます。',
  agentCancelTimeoutHint:'「停止」に Agent から応答がなかったため、このターンは中断として切り上げました。',
  agentStderrHint:'Agent アダプターのエラーは機密情報を除いて表示しています。原文はセッションログにのみ記録されます。',
  agentStderrNoDetailHint:'Agent アダプターが問題を報告しました。エラー原文はデスクトップのセッションログにのみ保存されています。',
  agentRestarted:agent=>`${agent} のセッションを再起動しました`,
  agentStallRestartHint:'同じセッションが短時間に繰り返し応答しなくなったため、次のメッセージは新しい Agent セッションで続行します。以前の会話を引き継げるかはその Agent の復元機能によります。切り替え後にどちらになったかをお知らせします。',
  agentRestartHint:'以前の Agent セッションが繰り返し応答しなくなったため、新しいセッションで続行しました。会話履歴は保持されますが、未完了のターンは再送信が必要です。',
  agentRestartFreshHint:'以前の Agent セッションが繰り返し応答しなくなったため、新しいセッションで続行しました。この Agent は以前の会話を復元できませんでした。必要な文脈はもう一度お伝えください。未完了のターンは再送信が必要です。',
  runtimeSources:{ system:'システム CLI', override:'カスタム CLI', bundled:'内蔵 Bridge', legacy_bundled:'内蔵 Codex' },
};

const acpProvidersJa = {
  sectionDesc:'サードパーティの中継サービス（API URL・モデル・キー）を設定し、ワンクリックで切り替えや公式ログインへの復元ができます。切り替えはこのマシンでその CLI を使うすべての入口（ターミナル、IDE プラグイン）に影響します。',
  agentCodex:'Codex', agentClaude:'Claude Code', agentKimi:'Kimi',
  official:'公式ログイン', current:'現在', external:'外部の中継設定を検出', externalDesc:'設定ファイルに現在のプロバイダーに帰属できない中継設定があります。外部ツールや手動で書き込まれた可能性があります。App の切り替えでは上書きされません。', keyOk:'キー保存済み', keyNone:'キー未設定', notEnabled:'未使用',
  switch:'切り替え', switchOk:'切り替えました', restoredOfficial:'公式ログインを復元しました', restoreOfficial:'公式に切り替え', deleted:'削除しました', uninstallDone:'アンインストール完了', providerKeyringWarning:'プロバイダー {provider} は削除されましたが、保存済みの認証情報をキーチェーンから削除できませんでした。必要に応じて残った項目を手動で削除してください。', keyringCleanupWarning:(count, details)=>`アンインストールは完了しましたが、${count} 件のプロバイダー認証情報のクリーンアップが完全ではありませんでした：${details}`, currentOverriddenByEnv:'切り替え済み · 環境変数で上書き', effectiveTitle:'有効な設定（CLI 設定ファイルより）', noAnthropicEndpointWarning:'このプロバイダーには Anthropic 互換エンドポイントがありません。Claude Code は Anthropic プロトコルのみをサポートします。エンドポイントが使えることを確認するか、他の中継を使用してください。', wireResponses:'Responses',
  edit:'編集', delete:'削除', addProvider:'プロバイダーを追加',
  providerName:'名前', providerNamePlaceholder:'例：テスト用中継', providerOther:'その他',
  presetAnthropic:'Anthropic 公式', presetOpenai:'OpenAI 公式', presetMoonshot:'Moonshot Kimi', presetKimiCode:'Kimi Code', presetDeepseek:'DeepSeek', presetZhipu:'Zhipu GLM', presetQwen:'Tongyi Qwen', presetDoubao:'Doubao', presetMinimax:'MiniMax', presetXai:'xAI Grok', presetOpenrouter:'OpenRouter', presetSiliconflow:'SiliconFlow', presetGroq:'Groq',
  baseUrl:'Base URL', baseUrlPlaceholder:'https://api.example.com/v1',
  wireApi:'接続プロトコル', wireAnthropic:'Anthropic 互換', wireOpenai:'OpenAI 互換', wireKimi:'Kimi ネイティブ',
  model:'モデル', modelPlaceholder:'例：claude-sonnet-4-5 / gpt-5.2', modelOptional:'任意',
  modelSlotsTitle:'個別モデル（opus / sonnet / haiku / fable / サブエージェント）', modelSlotsHint:'上のモデルが自動入力されています。個別に変更可能です。すべて必須です。空欄だとサブエージェントが公式トラフィックを使用します。', modelSlotsRequired:'5 つの個別モデルスロットはすべて必須です',
  slot_opus:'Opus スロット', slot_sonnet:'Sonnet スロット', slot_haiku:'Haiku スロット', slot_fable:'Fable スロット', slot_subagent:'サブエージェント',
  secretSet:'設定済み（値は非表示）',
  contextWindow:'コンテキスト長', contextWindowPlaceholder:'例：200000 / 1048576', contextWindowHint:'空欄の場合は CLI のデフォルト（200000）を使用します。誤った値を設定すると会話が早く打ち切られます。不明な場合は空欄にしてください。', contextWindowInvalid:'コンテキスト長は正の整数で入力してください',
  apiKey:'API Key', apiKeyPlaceholder:'API Key を入力', apiKeyHint:'切り替えには保存済みのキーが必要です',
  showKey:'表示', hideKey:'非表示',
  thirdPartyWarning:'Pinvou はお客様の API Key をアップロードしません。',
  cancel:'キャンセル', save:'保存', saving:'保存中…',
  deleteTitle:'プロバイダーを削除しますか？', deleteDesc:name=>`${name} と保存済みのキーを削除します。使用中の場合は公式ログインに自動復元されます。`, deleteConfirm:'削除',
  deleteKeyConfirm:'API Key 欄を空にすると保存済みのキーが削除されます。続行しますか？', apiKeyEmptyConfirm:'API キー未入力：このプロバイダーへの切り替えには保存済みのキーが必要です。保存しますか？',
  empty:'プロバイダーがありません', emptyHint:'サードパーティの中継を追加すると、ワンクリックで切り替えられます。',
  export:'エクスポート', import:'インポート',
  exportWarningTitle:'エクスポートファイルに平文キーが含まれます', exportWarningDesc:'エクスポートファイルには API Key が平文で含まれます。大切に保管し、他人と共有しないでください。テキストを選択して手動でコピーしてください。', selectAll:'すべて選択',
  importWarningTitle:'インポートファイルに平文キーが含まれる可能性があります', importWarningDesc:'JSON の出所が信頼できることを確認してください。API Key が平文で含まれる可能性があります。インポート後は他人に転送しないでください。',
  importDone:p=>`インポート完了：${p.imported} 件追加${p.idConflicts?`、${p.idConflicts} 件の id 競合を再生成`:''}${p.skipped?`、${p.skipped} 件の無効エントリをスキップ`:''}`,
  envConflictTitle:'環境変数の上書きを検出しました', envConflictDesc:'以下の環境変数が設定されており、設定ファイルより優先されます。プロバイダーの切り替えや公式ログインへの復元が反映されない場合があります。',
  cliSection:'CLI 状態', version:'バージョン', authenticated:'認証済み', notAuthenticated:'未認証', notInstalled:'未インストール',
  install:'インストール', installing:'インストール中…', cancelInstall:'インストールをキャンセル', installCancelled:'インストールをキャンセルしました', update:'更新', uninstall:'アンインストール', recheck:'再確認',
  installCmd:'実行コマンド', installLatest:'最新出力', phaseChecking:'セルフチェック中…', phaseInstalling:'ダウンロード・インストール中…', phaseDone:'完了', phaseFailed:'失敗', phaseCancelled:'キャンセル済み',
  rechecking:'再確認中…',
  login:'ログイン', logout:'ログアウト', loggedOut:'ログアウトしました', logoutRelayDisabled:'中継が有効です。公式ログインに戻ってからログアウトしてください。', loginWaiting:'ブラウザーでログインを完了してください…', openLoginUrl:'ログインリンクを開く', loginCodePlaceholder:'認証コードを貼り付け', submitCode:'送信',
  uninstallTitle:'{agent} をアンインストールしますか？', uninstallDesc:'インストール元（brew / npm / 公式スクリプト）に応じて CLI をアンインストールします。実行中のセッションがある場合はブロックされます。',
  uninstallCleanup:'設定ファイル・保存済みプロバイダー・キーも削除', uninstallCleanupHint:'デフォルトではオフ。削除後は復元できません',
  uninstallBusy:'アンインストール中…', loading:'読み込み中…', loadFailed:'読み込みに失敗しました', retry:'再試行', configUnreadable:'設定ファイルを解析できません', configUnreadableDesc:'この Agent の CLI 設定ファイルを解析できません。設定の上書きを避けるため切り替えをブロックしています。ファイルを修正または削除してから再試行してください。',
  sessionProvider:'セッションのプロバイダー', sessionProviderDesc:'このセッションで固定するプロバイダー。デフォルトはグローバル設定に従います', sessionOfficial:'グローバル設定に従う',
  faultManage:'プロバイダーを管理',
};

const jaBase = {
  ...browserJa,
        langTag: 'ja',
        acpAgent: 'ACP Agent',
        newChat: '新しいチャット', currentChat: '現在のチャット', searchChats: 'チャットを検索', scheduledPlans: '定期タスク', monitor: '稼働状態', multiAgentDesktopOnly: 'このスワーム会話は現在デスクトップアプリでのみ利用できます。', toolStore: 'プラグインセンター', cardPool: 'カードプール', recent: '履歴',   sidebarTaskList: 'タスク一覧', sidebarTaskFilter: 'フィルター', sidebarTaskFilterAll: 'すべて', sidebarTaskFilterPinned: '固定', sidebarTaskFilterCode: 'プロジェクト', sidebarTaskFilterCodeSessions: 'コードセッション', sidebarTaskFilterScheduled: '定期タスク', sidebarTaskSort: '並び替え', sidebarTaskSortPinnedFirst: '固定を優先', sidebarTaskSortRecent: '最近の更新', sidebarTaskEmpty: 'タスクはありません', sidebarViewAll: 'すべて表示', sidebarSection: 'タスクリスト', sidebarDateGrouping: '日付でグループ化', sidebarDateGroupingDesc: 'タスクを日付ごとにまとめ、今日分を既定で展開', chatSection: 'チャット', chatStreamingAnimation: 'ストリーミング応答のフェードイン', chatStreamingAnimationDesc: 'AIの応答のストリーミング中に、新しい内容をフェードインで表示します', sidebarNavExpand: 'ナビゲーションを展開', sidebarNavCollapse: 'ナビゲーションを折りたたむ', sidebarCollapseAll: '折りたたむ', sidebarExpandAll: '展開', sidebarTaskStyle: 'スタイル', sidebarResize: 'ドラッグでサイドバーの幅を調整、ダブルクリックでリセット', settings: '設定', tearoffTitle: '切り離し',  mobileMore: 'その他',
        archiveSession: '隠す', archiveConfirmTitle: 'このタスクを隠しますか？', archiveConfirmMessage: 'このタスクはサイドバーから外れます。', archiveConfirmDetail: '会話と成果物は削除されず、チャット管理ページから戻せます。', archiveConfirmAction: '隠す',
        archiveSuccess: '隠しました', archiveSuccessView: '表示',
        exportSessionArchive: 'セッションログを書き出す', exportSessionDone: path => `セッションログを ${path} に書き出しました`, exportSessionFailed: 'セッションログの書き出しに失敗しました', unknownError: '不明なエラー',
        sessionBatchFailed: n => `${n} 件のタスク操作に失敗しました。再試行してください。`,
           
        archivedDeleteTitle: '隠したタスクを削除しますか？', archivedDeleteMessage: 'このタスクと内容は完全に削除され、元に戻せません。', archivedDeleteAction: '削除',
        knowledge: 'ナレッジ', remoteKnowledge: '共有ナレッジ',
        remoteKbHeroTitle: '共有ナレッジ',       
        remoteKbDesc: 'この端末で作成するか、チームの共有ナレッジに参加します。', remoteKbRefresh: '更新', remoteKbConnectTitle: '共有ナレッジに参加',  remoteKbDeviceName: '名前を入力', remoteKbConnect: '接続', remoteKbConnected: '共有ナレッジに参加しました', remoteKbServers: '共有ナレッジ', remoteKbNoServers: '共有ナレッジはありません', remoteKbReady: '利用可能', remoteKbNotReady: '検索できません', remoteKbOffline: 'オフライン', remoteKbManage: '管理可能', remoteKbReadOnly: '読み取り専用',  remoteKbShowTrash: 'ゴミ箱を表示', remoteKbDisconnect: '切断', remoteKbRemoveConfirm: 'この端末の接続と、チャットにリンク中のすべてのコレクションを解除します。続行しますか？', remoteKbCollections: '共有コレクション', remoteKbCollectionName: '新しいコレクション名', remoteKbCreate: '作成', remoteKbCollectionCreated: 'コレクションを作成しました', remoteKbNoCollections: 'コレクションはありません', remoteKbDocuments: '文書', remoteKbChunks: 'チャンク', remoteKbRestore: '復元', remoteKbTrash: 'ゴミ箱へ', remoteKbTrashConfirm: 'このコレクションをゴミ箱へ移動しますか？文書は復元できます。', remoteKbFiles: '文書', remoteKbUpload: 'ファイルをアップロード',  remoteKbNoDocuments: '文書はありません', remoteKbStatusPending: '処理中', remoteKbStatusReady: '利用可能', remoteKbStatusFailed: '処理に失敗', remoteKbStatusUnknown: '状態不明', remoteKbDownload: '原本をダウンロード', remoteKbDownloaded: 'ダウンロードしました', remoteKbTestSearch: '検索テスト', remoteKbSearchPlaceholder: '質問またはキーワード', remoteKbSearch: '検索', remoteKbDesktopOnly: '共有ナレッジには PINVOU デスクトップ版が必要です。',
        remoteKbAddServer: '共有ナレッジに参加',  remoteKbNewCollection: '新規コレクション', remoteKbCancel: 'キャンセル', remoteKbClose: '閉じる', remoteKbCollapse: '閉じる', remoteKbDone: '完了', remoteKbUploading: '処理中…', remoteKbUploadTitle: '文書をアップロード', remoteKbStartUpload: 'アップロード', remoteKbRetryFailed: '失敗項目を再試行', remoteKbUploadingFile: 'アップロード中', remoteKbUploadDone: '完了', remoteKbUploadPendingIndex: '処理中', remoteKbUploadStillIndexing: '処理を継続中', remoteKbUploadIndexFailed: '処理に失敗', remoteKbUploadFailed: 'アップロード失敗', remoteKbUploadSuccess: '{count} 件の文書をアップロードしました',  remoteKbUploadRefreshFailed: '一覧を更新できませんでした：{error}', remoteKbFileName: '名前', remoteKbStatus: '状態', remoteKbSize: 'サイズ',
        remoteKbReplace: '文書を更新', remoteKbReplaced: '文書を更新しました', remoteKbLoadMoreDocuments: 'さらに読み込む', remoteKbLoadingMoreDocuments: '読み込み中…',
        remoteKbNearby: '近くの共有ナレッジ', remoteKbDiscovering: '近くの共有ナレッジを安全に確認しています…', remoteKbNearbyEmpty: '接続可能な LAN ナレッジサーバーが見つかりません', remoteKbManualConnect: '手動接続', remoteKbVerify: 'ID を確認', remoteKbVerifyIdentityDesc: 'ホストの「サービスと保守」に表示されるコードと比較し、完全に一致する場合のみ参加を申請してください。', remoteKbIdentityCode: 'サービス ID コード', remoteKbConfirmIdentity: 'コード一致 — 参加を申請', remoteKbBack: '戻る', remoteKbLan: 'LAN', remoteKbTailnet: 'Tailscale', remoteKbHostIdentity: 'サービス ID', remoteKbHostIdentityDesc: '新しい端末が初めて接続するときは、両方の端末でこのコードを照合してください。', remoteKbPublishLocal: 'ローカルコレクションを公開', remoteKbPublishDesc: '選択したコレクションと元文書をコピーします。公開後、ローカルと共有のコピーは独立します。', remoteKbPublishChoose: 'ローカルコレクションを選択', remoteKbPublishContinue: '準備', remoteKbPublishEmpty: 'このローカルコレクションにはまだ文書がありません', remoteKbPublishEnumerationCapped: '公開準備が {count} 件の文書を読み込んだ時点で列挙セーフティキャップ（上限 {cap}）に達しました。このままではキューが不完全になるため、何も準備していません。コレクションを小分けに分割してから公開してください', remoteKbNoLocalCollections: '公開できるローカルコレクションがありません',
        remoteKbJoinSource: '共有リンクまたはプライベートアドレス', remoteKbJoinSourcePlaceholder: '共有リンク、または 192.168.1.20:3210 を入力', remoteKbJoinHint: 'LAN、Tailscale の 100.x、*.ts.net:ポートに対応します。プライベート直結では先にサービス ID を確認します。',  remoteKbJoinRequested: '参加申請を送信しました', remoteKbPendingTitle: '承認待ち', remoteKbPendingDesc: '所有者の承認後、自動的に参加します。', remoteKbCancelRequest: '申請を取り消す', remoteKbOwner: '所有者', remoteKbGovern: '管理', remoteKbGovernTitle: '共有とメンバー', remoteKbPeopleTab: 'メンバーと招待', remoteKbServiceTab: 'サービスと保守',
        remoteKbShareTitle: 'チームを招待', remoteKbShareDesc: '共有リンクは既定で24時間有効で、複数人が申請できます。', remoteKbCreateShare: 'リンク作成', remoteKbAutoApproveRead: 'リンク有効中は読み取り専用申請を自動承認', remoteKbCopy: 'リンクをコピー', remoteKbLinkCopied: '共有リンクをコピーしました', remoteKbRecoveryCopied: '復旧コードをコピーしました', remoteKbCopyFailed: 'コピーできませんでした。テキストを選択して手動でコピーしてください。',  remoteKbRequestsTitle: '参加申請', remoteKbNoRequests: '保留中の申請はありません', remoteKbApproveRead: '読み取り', remoteKbApproveManage: '管理', remoteKbReject: '拒否', remoteKbStopShare: '停止', remoteKbAutoReadShort: '自動読取', remoteKbMembersTitle: 'メンバー', remoteKbThisDevice: 'この端末', remoteKbRevoked: '無効', remoteKbRestoreAccess: '復元', remoteKbRevokeAccess: '無効化', remoteKbMemberAccess: 'メンバー権限', remoteKbRemoveMember: 'メンバー「{name}」を削除', remoteKbRemoveMemberAction: 'メンバーを削除', remoteKbRemoveMemberConfirm: '「{name}」を完全に削除しますか？',
        remoteKbPromoteOwner: '所有者にする', remoteKbDemoteOwner: '所有者を解除', remoteKbPromoteOwnerConfirm: '「{name}」を所有者にしますか？', remoteKbDemoteOwnerConfirm: '「{name}」の所有者権限を解除しますか？', remoteKbModelTitle: 'セマンティック検索モデル', remoteKbModelReady: '利用可能', remoteKbModelMissing: '未ダウンロード', remoteKbModelDownloading: 'ダウンロード中。PINVOU 終了後も続行します', remoteKbDownloadModel: 'ダウンロード', remoteKbModelDownloadingAction: 'ダウンロード中', remoteKbPermanentDelete: '完全に削除', remoteKbPermanentDeleteConfirm: '「{name}」を完全に削除しますか？この操作は取り消せません。',
        remoteKbOtherNetwork: '別のネットワークアドレス（任意）', remoteKbOtherNetworkPlaceholder: '例：100.64.12.34:3210 または cube.ts.net:3210',
        remoteKbCreateHost: '共有ナレッジを作成', remoteKbHostCreated: '共有ナレッジを作成しました', remoteKbReconnectHost: 'このホストに再接続', remoteKbHostReconnected: 'ローカル管理接続を復元しました', remoteKbUpgradeHost: 'サービスを更新', remoteKbHostUpgraded: '共有ナレッジサービスを更新しました', remoteKbClientOutdatedTitle: '先に PINVOU を更新してください', remoteKbClientOutdatedDesc: 'PINVOU {appVersion} はホストサービス {serviceVersion} より古いため、データ保護のためサービスをダウングレードしません。', remoteKbHostProgressCreateTitle: '共有ナレッジを作成中', remoteKbHostProgressReconnectTitle: 'ローカル接続を復元中', remoteKbHostProgressUpgradeTitle: '共有ナレッジを更新中', remoteKbHostProgressPrepare: 'インストールファイルを準備しています', remoteKbHostProgressInstall: 'システム承認を待ち、サービスをインストールしています', remoteKbHostProgressConnect: 'ローカルサービスに接続しています', remoteKbHostProgressComplete: '完了しました', remoteKbHostProgressFailed: '操作を完了できませんでした', remoteKbHostProgressHint: 'システムの承認画面が表示された場合は許可してください。通常は1分以内に完了します。', remoteKbHostProgressRetry: '再試行', remoteKbNoLanEndpoint: 'チームから接続できる LAN アドレスが見つかりません。LAN に接続して再試行してください。', remoteKbHostSettings: 'ホスト設定', remoteKbHostSettingsDesc: 'このホストのバックアップ、復元、サービス管理を行います。', remoteKbDangerZone: '停止と削除', remoteKbDangerZoneDesc: 'ホストを停止してもデータは保持されます。サービスとデータを削除すると元に戻せません。', remoteKbBackup: 'バックアップを作成', remoteKbRestoreBackup: 'バックアップを復元', remoteKbRecoveryTitle: '復旧コードを保存', remoteKbRecoveryDesc: 'バックアップは暗号化されています。同じ端末での復元にはコードは不要ですが、別のホストへの移行には必要です。バックアップとは別に保管してください。', remoteKbCopyRecovery: '復旧コードをコピー', remoteKbRestoreTitle: '共有ナレッジを復元', remoteKbRestoreDesc: '同じホストでは復旧コードを空欄にし、このホストへ移行する場合は入力します。', remoteKbRecoveryPlaceholder: '移行時の復旧コード（同じホストでは空欄）', remoteKbSameHostMode: '同じホストでは現在のサービス ID とメンバーを保持し、ナレッジ内容だけを復元します。', remoteKbMigrationMode: '移行ではナレッジ内容だけを読み込み、新しいサービス ID を作成します。既存メンバーは再参加が必要です。', remoteKbRestoreAction: '復元を開始', remoteKbRestoreConfirm: 'このホストのナレッジ内容を復元しますか？現在の内容は置き換わりますが、サービス ID とメンバーは維持されます。', remoteKbMigrateConfirm: 'このバックアップを現在のホストへ移行しますか？現在の内容を置き換え、新しいサービス ID と所有者を作成します。', remoteKbRestored: '共有ナレッジを復元しました', remoteKbMigrated: '共有ナレッジをこのホストへ移行しました', remoteKbRemoveHost: 'ホストを停止', remoteKbDeleteHost: 'サービスとデータを削除', remoteKbRemoveHostConfirm: 'このコンピューターの共有ナレッジサービスを停止しますか？データは再開できるよう保持されます。', remoteKbDeleteHostConfirm: 'このコンピューターの共有ナレッジサービスと全データを完全に削除しますか？この操作は元に戻せません。', remoteKbHostRemoved: '共有ナレッジのホストを停止し、データを保持しました', remoteKbHostDeleted: '共有ナレッジサービスとデータを削除しました',
        outputs: '成果物',
        kbMount: 'ナレッジ', kbMountTitle: 'このチャットのコレクションを管理', kbMountPick: 'コレクションを選択', kbMountNone: 'コレクションがありません — 「ナレッジ」で作成または接続してください', kbMountRemove: 'すべて解除', kbMountRemoveOne: 'このコレクションを解除', kbMountEnable: '有効化', kbMountDisable: '無効化', kbMountEnabled: '有効', kbMountDisabled: '無効', kbMountCount: n => `${n} 個のナレッジ`,  kbMountNoModel: 'まず「ナレッジ → ローカル知識」で Embedding モデルをインストールするとリンクできます', kbMountNotReady: 'Embedding モデルを読み込み中、または読み込みに失敗したため、まだリンクできません',
        modeYolo: 'YOLO', modePlan: 'Plan', modeSwitchTitle: 'モード切替', modeYoloDesc: 'すぐ実行', modePlanDesc: '計画してから実行',
        modeAuto: 'Auto', modeAutoDesc: '通常操作は都度確認、ワークスペース内のファイル書き込みは確認なし',
        modeAutoUnsupportedHint: 'Web 版には承認カードがないため、Auto は新規チャットの既定にも、作成済みチャットの切り替え先にも利用できません',
        modeAskOnGuardrail: 'ガードレール命中時に確認', modeAskOnGuardrailDesc: 'オフにするとガードレール命中時はカードを出さず直接拒否されます',
        modeYoloConfirmTitle: 'YOLO モードに切り替えますか？', modeYoloConfirmBody: 'このモードでは、モデルがプロジェクトディレクトリを全自動で読み書きし、shell コマンドを実行できます。段階的な承認はありません。', modeYoloConfirmHint: '確認後はグローバルに記憶され、今後は表示されません。', modeYoloConfirmHintWeb: 'Web 版ではこの確認を保存できないため、YOLO に入るたびに再度表示されます。', modeYoloConfirmOk: '確認', modeYoloConfirmCancel: 'キャンセル',
         
        kbRescan: '再スキャン', kbScanning: 'スキャン中',  kbScanNow: 'このPCをスキャン',
          
         
        kbSearchPlaceholder: '例：先週のpdf、10mb以上の動画', 
         kbNoResults: '一致するファイルがありません', kbScanningHint: 'インデックス作成中…スキャン済み', kbFilesShowingFirst: n => `先頭の ${n} 件のみ表示`, kbLoadMore: 'さらに読み込む',
        kbEmptyHint: 'まだインデックスがありません。このPCをスキャンすると全ファイルを高速検索し重複を検出できます。',
         
          
        kbOpen: '開く', kbOpenFolder: 'フォルダを開く',
          
        kbSubFiles: 'ローカルファイル', kbSubKb: 'ローカル知識', kbSubRemote: '共有ナレッジ', kbSubOutput: '成果物',
        kbOutSub: 'PINVOU と一緒に作ったものをここにまとめます。',
         kbOutSearchList: '名前 / 元チャットで検索',
        kbOutCatAll: 'すべて', kbOutCatWeb: 'Web', kbOutCatDoc: '文書', kbOutCatImg: 'ポスター', kbOutCatPpt: 'PPT',
         
        kbOutGroupToday: '今日', kbOutGroupWeek: '今週',  kbOutGroupCount: (n) => `${n} 件`,
        kbOutMonthLabel: (y, m) => `${y}年${String(m).padStart(2, '0')}月`, kbOutGroupUnknown: '日時不明',
            kbOutColActions: '操作',
        kbOutTodayPrefix: '今日', kbOutWeekdays: ['日','月','火','水','木','金','土'],
          kbOutContinue: '続きを作る', kbOutNewProject: '新規プロジェクト', kbOutGallery: 'ギャラリー', kbOutList: 'リスト',  kbOutOpenFolder: 'フォルダを開く',
        kbOutEmpty: '成果物はまだありません', kbOutEmptyHint: 'PINVOU とチャットして作ったものがここに表示されます。',
        kbOutSkippedNotice: (n) => `${n} 件のセッション記録が大きすぎるか読み取れないため、その成果物は一覧に表示されません`,
        kbOutScanError: '成果物インデックスを現在読み取れません', kbOutRetry: '再試行',
        kbOutContinuePrefill: (name) => `「${name}」を続けて改善`, kbOutRequirementLabel: '依頼内容：', 
        kbCatAll: 'すべて', kbCatDoc: '文書', kbCatSheet: '表', kbCatPpt: 'スライド', kbCatPdf: 'PDF', kbCatImg: '画像', kbCatZip: '圧縮',
         kbAddToKb: '知識に追加', kbAdd: '追加', kbAddFiles: 'ファイル追加', kbAddFolder: 'フォルダーを追加', kbIndexing: '解析中',
        kbBrowseByType: 'タイプ別に表示',      kbAllFiles: 'すべてのファイル',  kbColName: 'ファイル名',  kbColSize: 'サイズ', kbColTime: '更新日時',   kbCollUnit: '件のコレクション', kbColColl: '所属コレクション', kbStatus: '状態',
        kbBannerTitle: 'AI 知識ベース · 専用知識ベースを構築', kbNewColl: '新規コレクション', kbEditColl: 'コレクションを編集', kbSave: '保存',
        kbEmbedOn: '意味検索が有効', kbEmbedOff: '意味検索未設定 · 全文検索のみ',
        kbModelTitle: 'Embedding モデル未インストール', kbModelDesc: 'ベクトル化と意味検索はローカルの Embedding モデルに依存します。ダウンロードして配置すると、AI がローカルファイルから回答できる知識ベースを作成できます。',
        kbModelLoadingTitle: 'Embedding モデルを読み込み中', kbModelLoadingDesc: 'ローカル意味検索を初期化しています。完了するとナレッジが自動的に利用可能になります。', kbModelFailedTitle: 'Embedding モデルの読み込みに失敗', kbModelFailedDesc: 'まず再読み込みしてください。ローカルファイルが不完全または破損している場合は、再ダウンロードして修復できます。',
        kbModelPkgName: 'PINVOU Embedding モデル', kbModelPkgSub: '多言語ベクトルモデル · int8 量子化 · CPU のみでローカル動作',
        kbModelChipDownload: '約 {n} MB', kbModelChipInstalled: 'インストール時 ~{n} MB', kbModelChipOffline: '完全オフライン', kbModelChipLang: '中国語・英語 / 多言語',
        kbModelItem1: 'bge-m3 多言語ベクトルモデル（int8 ONNX）', kbModelItem2: 'トークナイザーとモデル設定ファイル', kbModelItem3: 'CPU 推論・ネットワークと GPU 不要',
        kbModelDownloadBtn: 'ダウンロードしてセットアップ', kbModelFoot: '一度インストールすればオフラインで利用可 · ダウンロード中も他機能を利用可能',
        kbModelRetryBtn: '再読み込み', kbModelRepairBtn: '再ダウンロードして修復', kbModelLoading: 'モデルを読み込み中…',
        kbModelNotLoadedTitle: 'モデルはインストール済み · 未読み込み', kbModelNotLoadedDesc: 'Embedding モデルはこの端末にありますが、まだメモリに読み込まれていません（意味検索の需要がまだなかったため。インストール途中の中断でもこの状態で止まります）。今すぐ読み込むか、ファイルを取り込むと自動的に読み込まれます。', kbModelLoadNowBtn: '今すぐ読み込む',
        kbModelStageDownload: 'モデルファイルをダウンロード中…', kbModelStageVerify: '検証中…', kbModelStagePrepare: 'モデルを準備中…', kbModelStageDone: '完了', kbModelCancelBtn: 'ダウンロードをキャンセル', kbModelCancelling: 'キャンセル中…', kbModelCancelled: 'ダウンロードをキャンセルしました',
        kbEmbedUnsupported: 'このプラットフォームではローカル Embedding モデルは利用できません',
        kbEmbedWebTitle: 'ローカル Embedding モデルはデスクトップアプリでセットアップしてください', kbEmbedWebDesc: 'Web クライアントはローカルモデルをダウンロード・配置できません。ペアリングされたデスクトップアプリでインストールすると、ここでもセマンティック検索を利用できます。',
        kbStep1: 'ローカルファイル選択', kbStep2: 'AI 解析とインデックス', kbStep3: '会話で自動引用',
        kbMyColls: 'マイコレクション', kbNoColls: 'コレクションがありません。「新規コレクション」で開始。', kbNoCollsShort: 'コレクションがありません。まず作成してください。',
        kbDocs: '文書', kbUncat: '未分類', kbCollFiles: '知識内のファイル', kbBlocks: 'ブロック', kbSkipped: 'スキップ',
        kbStReady: '準備完了', kbStIndexing: '解析中', kbStPending: '保留',
        kbImportInterrupted: '未完了のインポートがあります', kbImportInterruptedHint: '前回までの進捗は保存されています。未完了のファイルまたはブロックから再開できます。', kbResumeImport: 'インポートを再開', kbCancelImport: 'タスクをキャンセル',
        kbImportProgress: 'ファイル進捗', kbCurrentFile: '現在のファイル：', kbChunkProgress: 'ブロック進捗', kbFailedFiles: '失敗したファイル', kbRetryFile: '再試行', kbImportErrors: '失敗', kbImportDoneWithErrors: '一部のファイルでインポート失敗',
        kbImportDoneSkipped: 'インポート完了——一部のファイルがインデックス規則で除外されました', kbSkippedByExcluder: (n) => `${n} 件のファイルがインデックス規則で除外されました（未対応の形式、除外フォルダーは探索しません）`,
        kbResumeImportFailed: 'インポートの再開に失敗しました', kbCancelImportFailed: 'インポートのキャンセルに失敗しました', kbRetryImportFailed: 'ファイルの再試行に失敗しました',
        kbLoadMoreFailedFiles: '失敗したファイルをさらに読み込む', kbLoadingFailedFiles: '読み込み中…', kbLoadFailedFilesFailed: '失敗したファイルの読み込みに失敗しました',
        kbDocsShowingFirst: n => `先頭の ${n} 件のみ表示`,
        kbLoadMoreDocs: '文書をさらに読み込む',
        kbDocsRefreshFailed: '文書リストの更新に失敗しました。表示が不完全な可能性があります',
        kbDocsRetryRefresh: '再読み込み',
        kbDeleteColl: 'コレクション削除', kbRemove: '削除', kbCollEmpty: '文書がありません。「ファイル追加」で追加。', kbNoCollFiles: 'ナレッジにファイルがありません', kbAllColls: 'すべて', kbDelCollConfirm: 'コレクション「{n}」を削除しますか？', kbDelCollWarn: 'このコレクションの索引（{c} 件の文書）のみ削除します。ディスク上の元ファイルは削除されません。', kbDelete: '削除', kbRemoveDocConfirm: 'ナレッジから「{n}」を削除しますか？', kbRemoveDocWarn: 'ナレッジ内の索引のみ削除します。ディスク上の元ファイルは影響を受けません。', kbRemoveFailed: '文書を削除できませんでした', 
                  kbCollNamePh: 'コレクション名', kbCollCatPh: 'カテゴリ（任意）', kbCancel: 'キャンセル', kbCreate: '作成',
        sysStatus: 'システム状態',  gpu: 'GPU', gpuUnavail: '状態を取得できません', 
        vram: 'VRAM 使用量', core: 'コア使用率', temp: '温度', power: '消費電力', unifiedMem: 'ユニファイドメモリ',
        ram: 'システムメモリ (RAM)',
        ctx: 'コンテキスト長',  queue: 'タスク待ち', ttft: 'TTFT', tps: 'TPS（生成速度）',          app: 'アプリサービス',
        curVer: '現在のバージョン',  uptime: '稼働時間', runningMemory: '実行メモリ', temporaryMemory: '一時メモリ', localProcessor: 'ローカル演算', processorLoad: 'プロセッサ負荷', graphicsLoad: 'グラフィック負荷', sharedMemory: '共有メモリ', deviceTemp: 'デバイス温度', currentModel: '現在のモデル', localRunning: 'ローカル実行', remoteService: 'リモート', available: '利用可能', unavailable: '利用不可', historyReuse: '履歴再利用率',  modelReadAmount: 'モデル読込量', modelOutputAmount: 'モデル出力量', modelReadHint: '入力が多いほど応答は遅く、消費も増えます', modelOutputHint: '出力が多いほど返信は長く、消費も増えます', resetCount: 'カウントをリセット', contextHint: '保持できる会話範囲', queueHint: '処理中 / 待機中', ttftHint: '返信開始までの待ち時間', tpsHint: '返信の出力速度', reuseHint: '高いほど速く、Token も節約', totalMemory: '総メモリ',
        light: 'ライト', dark: 'ダーク', followSystem: 'システムに従う',
        
        
          
        
        
        
        
        
        
        
        
        
        
        
        
        
        
        
        
        modelPresetLocalVllm: 'ローカルモデル（デフォルト）',
        modelPresetDeepseek: 'DeepSeek',
        modelPresetKimi: 'Kimi',
        modelPresetOpenaiCompatible: 'OpenAI 互換',
        modelPresetOpenaiResponses: 'OpenAI Responses 互換',
        modelPresetOpenai: 'OpenAI',
        modelPresetAnthropic: 'Anthropic Claude',
        modelPresetGemini: 'Google Gemini',
        modelPresetXai: 'xAI Grok',
        modelPresetQwen: 'Qwen（通義千問）',
        modelPresetDoubao: 'Doubao',
        modelPresetMinimax: 'MiniMax',
        modelPresetGlm: 'Zhipu GLM',
        modelPresetMimo: 'Xiaomi MiMo',
        
        customBaseUrl: 'API ベース URL',
        modelContextWindow: 'コンテキスト長（tokens）',
        
        
                clearSearch: '検索をクリア', clearInput: '入力をクリア', sendMsg: '送信', apiKeyGateTitle: 'API Key の設定が必要です', apiKeyGateDesc: '現在のモデルはクラウドモデルです。チャットを開始するには API Key を設定してください。', apiKeyGateBtn: '設定する',
        
        detectingLocalVllm: '検出中…',
        
        
        setActiveModel: 'デフォルトに設定',
        modelFormAddTitle: 'モデルを追加', modelFormEditTitle: 'モデルを編集', modelDisplayName: '表示名',
        testConnection: '接続テスト', testingConn: 'テスト中…', modelSaveBtn: '保存', manageModels: 'モデルを管理…',
         modelSwitchBusy: '生成中のため切り替え不可', modelNonePick: 'モデルを選択', 
        modelGroupPreset: 'プリセット', modelGroupCustom: 'カスタム',
        thinkingDepth: '思考の深さ', thinkingDepthTiers: { off: 'オフ', low: '低', medium: '中', high: '高', max: '最大' },
        thinkingDepthDesktopOnly: '思考の深さの変更はデスクトップアプリで行う必要があります',
        saveModelFailed: '思考の深さの保存に失敗しました。もう一度お試しください',
        
        
        
        uiRemote: {
          title:'モバイル遠隔操作', desc:'「アクセスを有効化」で遠隔操作リンクを確立します。ローカルフォルダーへのアクセスは、個別に取り消せる別の許可です。リンクは信頼できる相手とのみ共有してください。', browser:'ブラウザー接続', stop:'停止', close:'閉じる', qrAlt:'遠隔操作 QR コード', qrHint:'スマートフォンでスキャンするか、下のリンクをコピーしてください', link:'遠隔操作リンク', linkHint:'QR コードとリンクは同一で、再起動後も有効です。更新または停止すると古いリンクは直ちに無効になります。', generating:'遠隔操作リンクを生成中…', notStarted:'遠隔操作は有効になっていません。', copy:'リンクをコピー', refresh:'QR コードを更新', enable:'アクセスを有効化', allowWorkspace:'ローカルフォルダーを許可', workspaceAllowed:'このリンクにはローカルフォルダーへのアクセスが許可されています', revokeWorkspace:'フォルダー許可を取り消す', registerHints:{ rotate_credentials:'Web アクセスがこのデスクトップの資格情報を拒否しました。デスクトップで Web アクセスをローテーションして新しいリンクを発行してください。', rotate_recover_config:'保存された Web アクセス設定が壊れています。デスクトップで Web アクセスをローテーションして復旧してください。', update_desktop:'リレーはより新しいプロトコルを要求しています。デスクトップアプリ（および自己ホストのリレーがあればそれも）を最新版に更新して Web アクセスを復元してください。' }, revocationHints:{ deferred_full_queue:'ローカルでは停止しましたが、旧資格情報のリモート失効意図が記録できませんでした（失効キューが満杯）：旧リンクは中継の有効期限切れまたは手動削除まで相手側で参加可能なままです。再ローテーションで記録されるのは現在の資格情報の失効のみで、破棄済みの意図は補記できません。旧承認を手動で削除するか、中継の期限切れをお待ちください。' }, refreshTitle:'QR コードを更新しますか？', refreshDesc:'古い QR コードとリンクは直ちに無効になり、現在のブラウザー接続も切断されます。新しい QR コードをスキャンするか、新しいリンクをコピーして再接続してください。すでに許可されたローカルフォルダーのアクセスは新しいリンクにも引き継がれます。', refreshing:'更新中…', updated:'遠隔操作の状態を更新しました。',           status:{ idle:['未有効','有効にすると長期利用可能な遠隔操作リンクを作成します。'], starting:['開始中','遠隔操作接続を作成しています。'], connecting_relay:['接続中','リレーに接続しています…'], waiting_web_client:['ブラウザー待ち','スマートフォンまたはパソコンのブラウザーにリンクを貼り付けてください。'], web_client_connected:['ブラウザー接続済み','ブラウザーがこのデスクトップに接続しています。'], web_client_disconnected:['ブラウザー切断','リンクは引き続き有効で、いつでも再接続できます。'], revoked:['リンク無効','遠隔操作をもう一度有効にしてください。'], stopped:['停止済み','このパネルを開くと再度有効にできます。'], error:['接続エラー','遠隔操作は一時的に利用できません。再試行してください。'] },
        },
        uiMonitor: { bridgeNotReady:'ブリッジ未準備', readFailed:'読み込み失敗', reading:'読み込み中', unverified:'未確認', authFailed:'認証失敗', bridgeError:'モニターブリッジが未準備です。Tauri アプリのウィンドウで開いてください。', activity:'実行状況' },

        uiSettings: { common:'一般', system:'システム', general:'一般', model:'モデル', search:'検索', memory:'メモリ', community:'ユーザーコミュニティ', permissions:'権限と環境', update:'更新', help:'ヘルプとフィードバック', appearance:'外観', language:'表示言語', languageDesc:'アプリの表示言語を切り替えます', theme:'テーマ', themeDesc:'システムに従う、またはライト/ダークを選択', notifications:'通知', taskNotice:'タスク完了通知', taskNoticeDesc:'タスク完了時にシステム通知を表示', inputNotice:'入力待ち通知', inputNoticeDesc:'タスクが返信を待っているときにシステム通知を表示。「タスク完了通知」がオフの場合は表示されません', sessionsSection:'セッション', importSessionsArchive:'セッションバックアップをインポート', importSessionsDesc:'セッションアーカイブ（.tar.xz）またはセッション記録（.json）を選択してセッション一覧に復元します。同じ ID のセッションは自動的にスキップされます', importingSessions:'インポート中…', importSessionsDone:(imported, skipped, failed, artifactsFailed) => `${imported} 件のセッションをインポートし、${skipped} 件をスキップ（既存）、${failed} 件が失敗しました${artifactsFailed ? `（${artifactsFailed} 件は成果物がないままインポートされました。セッションを削除して再インポートすると再試行できます）` : ''}`, importSessionsFailed:'セッションのインポートに失敗しました', voiceShortcuts:'音声ショートカット', voiceShortcutEnable:'Alt 音声ショートカットを有効化', voiceShortcutEnableDesc:'Alt で音声入力を開始します。入力欄にテキストがある場合は、Alt で現在のテキストを音声編集します。既定ではオフです。', voiceShortcutHelp:'Alt 音声ショートカットの説明を表示', voiceShortcutUnsupportedDesc:'Alt グローバルショートカットは Windows のみ対応しています。このプラットフォームでは、アプリのウィンドウ内で Alt 音声入力を利用できます。', voicePostprocess:'スマート整形', voicePostprocessDesc:'認識テキスト（入力欄の既存下書きも含む）を設定済みのモデルサービスへ送り、誤りを修正して構造化入力に整理します。オフの場合は端末内のルール修正のみ行います。', voiceShortcutWebDesc:'ブラウザーではアプリウィンドウ内で Alt 音声入力を利用できます。グローバルショートカットは利用できず、転写のみでスマート整形と音声編集は行われません。', globalShortcuts:'グローバルショートカット', globalShortcutEnable:'グローバルショートカットを有効化', globalShortcutEnableDesc:'ウィンドウがバックグラウンドにあっても、ショートカットでいつでも前面に表示できます。既定ではオフです。', globalShortcutAccelerator:'キーの組み合わせ', globalShortcutPlaceholder:'例：Ctrl/Cmd+Alt+P', globalShortcutInvalid:'ショートカットの形式が無効です。修飾キーとキーを少なくとも1つずつ組み合わせてください。', globalShortcutConflict:'ショートカットを適用できませんでした。この組み合わせは他のアプリで使用されている可能性があります。', globalShortcutUnsupportedDesc:'このデスクトップ環境ではグローバルショートカットを利用できません（例：Wayland セッション）。', globalShortcutSaveFailed:'ショートカット設定の保存に失敗しました。もう一度お試しください。', desktopAssistant:'デスクトップアシスタント', pet:'デスクトップコンパニオン', petDesc:'デスクトップに常駐コンパニオンを表示', version:'バージョン', currentVersion:'現在のバージョン', releaseNotes:'更新内容', noReleaseNotes:'更新内容はありません', downloading:p=>`更新をダウンロード中 ${p}%`, installingUpdate:'更新をインストール中…', installerStarted:'インストーラー起動済み', cancelDownload:'ダウンロードをキャンセル', providers:'ACP' },
        uiSettingsDetail: { modelSection:'モデル', settingsLoadFailed:'設定ページの読み込みに失敗しました', addModel:'モデルを追加', envManaged:'環境変数で管理されるモデル設定はここに表示されますが、変更は環境変数側で行う必要があります。', localModel:'ローカルモデル', defaultTag:'デフォルト', edit:'編集', delete:'削除', noModels:'モデルがありません', localDefaultName:'ローカル Qwen3.6', searchList:'検索ソース一覧', setDefault:'デフォルトに設定', addSearch:'検索ソースを追加', searchDescriptions:{ bing:'内蔵検索', metaso:'中国語検索サービス', bocha:'検索サービス', baidu:'Qianfan AI 検索', tavily:'海外検索サービス' }, searchSourceHint:'内蔵検索はキー不要で利用できます。選択したサービスが失敗した場合は自動的に内蔵検索へフォールバックします。中国語の長い検索には中国語検索サービスの追加がおすすめです。', memoryTypes:{ preference:'長期の好み', work_context:'業務コンテキスト', current_focus:'現在の注目事項', recent_activity:'最近のアクティビティ' }, memoryDetail:'メモリ詳細', content:'内容', editTitle:label=>`${label}を編集`, userCallName:'ユーザーの呼び名', assistantNickname:'アシスタントの呼び名', callNameDesc:'アシスタントがあなたを呼ぶ名前', assistantNameDesc:'あなたがアシスタントを呼ぶ名前', unnamedMemory:'無題のメモリ', view:'表示', enableMemory:'メモリを有効化', enableMemoryDesc:'PINVOU が呼び名、好み、業務コンテキスト、最近の事項を記憶します', profile:'プロフィール', notSet:'未設定', longMemory:'長期メモリ', shortMemory:'短期メモリ', noLongMemory:'長期メモリはありません', noShortMemory:'短期メモリはありません', system:'システム', advancedPermission:'高度な実行権限', advancedPermissionDesc:'環境設定などの高度なコマンド実行を許可します', missing:'不足', installMissing:'不足している依存関係をインストール', feedbackTitle:'問題または提案を送信', feedbackDesc:'画像と動画を添付できます。送信前にプライバシー通知を表示します', submitFeedback:'フィードバックを送信', editSearch:'検索ソースを編集', apiKeyPlaceholder:'API Key を入力', hide:'非表示', show:'表示', cancel:'キャンセル', save:'保存', restartSearchTitle:'検索設定を適用するため再起動しますか？', restartLanguageTitle:'言語設定を適用するため再起動しますか？', restartSearchDesc:'更新した検索ソースや認証情報を利用するにはアプリの再起動が必要です。', restartLanguageDesc:'表示言語を変更しました。再起動するとアシスタントの応答言語にも反映されます。', later:'後で', restartNow:'今すぐ再起動', deleteModelTitle:'モデルを削除しますか？', deleteModelDesc:'モデル設定と保存済み認証情報を削除します。', deleteModel:'モデルを削除', deleteSearchTitle:'検索ソースを削除しますか？', deleteSearchDesc:name=>`${name} と保存済み認証情報を削除します。`, deleteSearch:'検索ソースを削除', addSearchDesc:'検索ソースを選択して必要な認証情報を入力します', closeSettings:'設定を閉じる', chooseModelDesc:'モデルを選択して必要な認証情報を入力します', collapse:'閉じる', change:'変更', customModel:'カスタムモデル', localModelName:name=>name ? `ローカル ${name}` : 'ローカルモデル', apiKeyReadFailed:'API Key の読み込みに失敗しました', localModelId:'ローカルモデル ID', modelId:'モデル ID', modelIdPlaceholder:'モデル ID を入力', customModelTitle:provider=>`カスタム ${provider} モデル`, customModelDesc:'モデル ID を手動入力', customLocalDesc:'ローカルサービスが公開するモデル ID を入力', customCompatibleDesc:'モデル ID とサービス URL を手動入力', modelDescriptions:{            } },
        uiPetSettings: { choose:'コンパニオンを選択', placeholder:'開発中', preparing:'アニメーションを準備中', animationFailed:'アニメーションの読み込みに失敗', coverFailed:'カバーの読み込みに失敗', retry:'再試行', pets:{ lingling:{name:'リンリン',description:'星模様の巻き尾で、軽やかに寄り添います'}, langlang:{name:'ランラン',description:'黒い服と眼鏡で、落ち着いて寄り添います'}, 'ace-taffy':{name:'Ace Taffy',description:'ピンクの髪と王冠で元気に応援します'} } },
        uiScheduled: { title:'定期タスク', newTask:'新規タスク', templates:'おすすめテンプレート', myTasks:'マイタスク', loading:'定期タスクを読み込み中…', empty:'一致する定期タスクはありません', view:n=>`定期タスクを表示: ${n}`, useTemplate:n=>`${n} テンプレートを使用`, running:'タスク実行中', unread:'未確認の実行会話', navUnreadAria:'定期タスクに未確認の実行会話があります', closeError:'エラーを閉じる', deleteTitle:'定期タスクを削除しますか？', deleteDescription:n=>`「${n}」の今後の実行を停止してタスクリストから削除します。これまでの実行履歴は保持されます。`, cancel:'キャンセル', delete:'削除', save:'保存', filterAll:'すべて', filterActive:'有効', filterPaused:'一時停止', active:'有効', paused:'一時停止', enabled:'有効', unknown:'不明', notScheduled:'未予定', noSchedule:'予定なし', waitingDispatch:'実行待ち', soon:'まもなく実行', nextRun:(time,remaining)=>`次回 ${time}（${remaining}）`, date:(month,day)=>`${month}月${day}日 `, daysAfter:(days,hours)=>`${days}日${hours ? `${hours}時間` : ''}後`, hoursAfter:(hours,minutes)=>`${hours}時間${minutes ? `${minutes}分` : ''}後`, minutesAfter:(minutes,seconds)=>`${minutes}分${seconds}秒後`, secondsAfter:seconds=>`${seconds}秒後`, runStatus:{ queued:'待機中', running:'実行中', completed:'完了', failed:'失敗', canceled:'キャンセル済み' }, weekdays:[['月曜日','月'],['火曜日','火'],['水曜日','水'],['木曜日','木'],['金曜日','金'],['土曜日','土'],['日曜日','日']], hourCount:n=>`${n} 時間`, choose:'選択してください', currentModel:'現在のモデル', reselectModel:n=>`モデルを再選択 · ${n}`, repeatOptions:{ workdays:'平日', daily:'毎日', weekly:'毎週', hourly:'毎時', cron:'カスタム', once:'一回のみ' }, repeat:'繰り返し', interval:'間隔', dateLabel:'曜日', startTime:'開始時刻', time:'時刻', chooseRepeat:'繰り返し頻度を選択', chooseInterval:'時間間隔を選択', chooseDate:'実行曜日を選択', chooseStartTime:'開始時刻を選択', chooseRunTime:'実行時刻を選択', setStart:'開始時刻を設定', cronExpr:'CRON式', cronExprAria:'CRON式を編集', cronExprHint:'標準5フィールドcron：分 時 日 月 曜日、例 30 9 1 * *（毎月1日 09:30）。分は固定値にしてください', cronExprInvalid:'式が無効です：5フィールド、分は0-59の固定値、他のフィールドも範囲内の値が必要で、指定した月に存在する日であること', createFromTemplate:'テンプレートから作成', closeCreate:'新規タスクを閉じる', taskName:'タスク名', taskNamePlaceholder:'例：毎日のデータバックアップ', taskPrompt:'実行内容', taskPromptPlaceholder:'実行ごとに行う作業を入力…', saveTask:'タスクを保存', editTask:'タスクを編集', closeDetail:'タスク詳細を閉じる', taskNameAria:'定期タスク名', taskPromptAria:'定期タスクの説明', aiModel:'AI モデル', chooseModel:'定期タスクのモデルを選択', runningStatus:'実行状態', nextExecution:'次回実行', enableTask:'タスクを有効化', runNow:'今すぐ実行', openFolder:'フォルダーを開く', runHistory:'実行履歴', records:n=>`${n} 件`, noRecords:'記録なし', openRun:'実行会話を開く', noOpenRun:'この実行には開ける会話がありません', openRunLabel:s=>`実行記録を開く：${s}`, viewRunResult:'会話を開いて結果を確認', noRunSession:'開ける会話がありません', noRunHistory:'実行履歴はありません', saveState:{ saving:'保存中…', saved:'保存しました', invalid:'名前と実行内容を入力してください', error:'保存に失敗しました' }, pause:n=>`${n} を一時停止`, resume:n=>`${n} を再開`, templateMap:{ 'daily-brief':{name:'デイリーブリーフ',schedule:'毎日 8:00',description:'重要ニュース、業界動向、接続済み業務システムの社内通知をまとめます',prompt:'過去24時間の重要ニュースと業界動向を出典・リンク付きでまとめます。Lark または WeCom 接続時は社内通知も追加します。ユーザーのディレクトリはスキャンせず、結果はタスクのワークスペースに保存します。'}, 'follow-up-monitor':{name:'フォローアップ確認',schedule:'平日 9:00',description:'期限超過・期限間近の項目を整理し、リスクと次の対応を示します',prompt:'接続済みの Lark または WeCom から、期限超過・本日期限・今後3営業日以内の項目をまとめ、優先度別にリスクと次の対応を示します。確認と整理のみで、送信・承認・変更は行いません。ユーザーのディレクトリはスキャンしません。'}, 'weekly-review':{name:'週間レポート',schedule:'金曜日 16:00',description:'今週の業務記録から構造化された週間レポートを作成します',prompt:'接続済みの Lark または WeCom の今週の予定・ToDo・業務メッセージから週間レポートを作成し、進捗・残課題・リスク・来週の計画を含めます。ユーザーのディレクトリのスキャンや自動送信は行いません。'}, 'memory-organize':{name:'メモリ整理',schedule:'平日 9:30',description:'長期メモリを定期整理：重複の統合、不要項目の削除、表現の修正',prompt:'長期メモリを定期的に整理します：重複エントリを統合し、古いまたは無効な項目を削除し、曖昧な表現を修正して、メモリを簡潔で正確に保ちます。このタスクは会話を開かずに自動実行されます。メモリの整理のみを行い、メッセージの送信やその他の変更は行いません。'} }, noDeliveryTarget:'配信先の記録を取得できません', targetSession:'配信先セッション', deliveredTo:id=>`セッション ${id} に配信済み` },
        uiChat: { installedReady:'インストール済み · 最初の質問で有効化', welcomeOptInFailed:'ツールの有効化に失敗しました。この質問はツールなしで実行されます。入力欄のツールリストから再試行してください', sceneModes:{ personalWorkbench:'パーソナルワークベンチ', documentWriting:'公文書作成', poster:'ポスター', dataVisualization:'データ可視化', pptDesign:'PPT デザイン', clear:label=>`${label}を解除` }, askMe:'質問してみて', naturalQuestion:'自然な言葉で質問できます。', backRuns:'定期タスクの実行履歴に戻る', scheduledRun:'定期タスクの実行', runRecords:'実行履歴', asrUnavailable:'音声認識がインストールされていません。デスクトップアプリでインストールしてから再試行してください。', gotIt:'了解', asrDownloadTitle:'音声認識モデルをダウンロード', asrEnableTitle:'ローカル音声認識を有効化', asrRuntimeMissing:'ローカル音声認識ランタイムがありません。アプリを修復または再インストールしてください。モデルのみ不足している場合はここからダウンロードできます。', asrReadyNotice:'音声モデルの準備ができました。マイクをクリックして録音を開始できます。', asrFirstUse:(size,ffmpeg)=>`初回利用時に音声認識モデル（${size}${ffmpeg ? ' + ffmpeg' : ''}）をダウンロードします。モデルと音声認識は端末内で動作し、音声が外部に送信されることはありません。スマート整形を有効にすると、認識テキスト（入力欄の既存下書きも含む）が設定済みのモデルサービスへ送られ、修正・整形されます。`, sizeModelOnly:'約 254 MB', sizeFull:'約 174～254 MB', asrStages:{ ffmpeg:'ffmpeg をインストール中（システムの認証画面が表示される場合があります）…', verify:'モデルの整合性を確認中…', cancelling:'ダウンロードをキャンセル中…', done:'完了', cancelled:'キャンセル済み', failed:'ダウンロードに失敗しました。再試行してください。', preparing:'準備中…' }, downloadingModel:p=>`モデルをダウンロード中 ${p}`, cancelling:'キャンセル中…', cancelDownload:'ダウンロードをキャンセル', cancel:'キャンセル', repairInstall:'インストールを修復', downloadModel:'モデルをダウンロード', install:'インストール', recordedRecent:'最近のアクティビティを記録しました', viewMemory:'メモリセンターで確認できます', memoryUpdated:'メモリを更新しました', processed:'処理済み', candidate:'メモリ候補', remember:'記憶する', ignoreOnce:'今回は無視', neverAsk:'今後表示しない', memoryMeta:{ current_focus:{label:'現在の注目事項',prompt:'この注目事項を記憶できます',hint:'現在進めている作業の理解に利用します。',notice:'今後の会話でこの最近の事項を参照します。'}, recent_activity:{label:'最近のアクティビティ',prompt:'このアクティビティを記憶できます',hint:'直前に完了した作業の理解に利用します。',notice:'今後の会話でこの完了内容を参照します。'}, work_context:{label:'業務コンテキスト',prompt:'この業務コンテキストを記憶できます',hint:'長期的な業務コンテキストの理解に利用します。',notice:'今後の会話でこの長期コンテキストを参照します。'}, profile:{label:'呼び名',prompt:'この呼び名を記憶できます',hint:'今後この呼び名で会話します。',notice:'今後の会話でこの呼び名を使用します。'}, preference:{label:'好み',prompt:'この好みを記憶できます',hint:'今後の応答をこの好みに合わせます。',notice:'今後の会話でこの好みを参照します。'} } },
        uiChatExtra: { transferRevision:type=>`Pinvou · ${type} · 修正を引き継ぎ`, draftingScheduled:'⏰ 定期タスクの下書きを準備中…' },
        uiToolStore: { title:'プラグインセンター', search:'コネクター、スキル、プラグインを検索', installedOnly:'インストール済みのみ', results:'検索結果', back:'プラグインセンターに戻る', modePlain:'通常セッション', modeCode:'コードセッション', modeVisibilityHint:'セッションモードごとにプラグインの表示を設定', manageVisibility:'表示を管理', doneManagingVisibility:'完了', guide:{ title:'プラグインガイド', close:'閉じる', dragTitle:'ドラッグでインストール', dragDesc:'標準スキル、単一の .md、MCP サービス、または Pinvou プラグインの .zip をこのウィンドウに直接ドラッグするとインポートできます。右上の「アップロード」でファイルを選ぶこともできます。', typesTitle:'対応形式', types:['標準スキル（SKILL.md フォルダ）','単一の .md スキルファイル','MCP サービス','Pinvou プラグインパッケージ（推奨）'], formatsNote:'標準スキル、.md、MCP、Pinvou プラグインパッケージはすべてインポート可能です。Pinvou プラグインパッケージは推奨の標準形式であり、それ以外は自動で正規化されます。', dragHintShort:'パッケージをドラッグしてカスタムプラグインを追加', introTitle:'Pinvou プラグインパッケージとは', introDesc:'1 パッケージ = 1 カード = 1 スイッチ。スキル、MCP サービス（またはその組み合わせ）を zip にまとめ、インポート時に内容から型を自動判定・検証して登録し、ストアとランタイムで統一してオン/オフ・アンインストールします。', specTitle:'プラグインパッケージ仕様', specDesc:'完全な仕様は「プラグインパッケージ仕様」を参照：zip レイアウト、plugin.json（schema v1）、mcp manifest.json、SKILL.md、アイコン、命名の安全性。', downloadSpec:'仕様書をダウンロード（Markdown）', downloadHint:'ダウンロードしてサードパーティの作者に配布できます。デスクトップ版では保存ダイアログが開きます。' } },
        artifactPreview: { download:'↓ ダウンロード', openExternal:'↗ 外部で開く', loading:'読み込み中…', fileMissing:'ファイルが存在しないか削除されました', readFailed:e=>`読み取りに失敗: ${e}`, imageReadFailed:e=>`画像の読み取りに失敗: ${e}`, previewUnsupported:'このタイプはプレビューに対応していません', visualWarningTruncatedPages:'ページ数が多いため、先頭30ページのみを描画します', visualWarningConvertFailed:'このファイルはプレビューできません（変換に失敗したか、描画コンポーネントがありません）', visualWarningPreviewTooLarge:'このファイルは大きすぎるためアプリ内でプレビューできません', downloadArtifact:'↓ 成果物をダウンロード', openExternalArtifact:'↗ 外部で開く' },
        uiToolDetails: { tools:{
          ima:{ title:'Tencent ima', subtitle:'OpenAPI で ima のノートとナレッジベースを操作', latency:'クラウド', desc:'Tencent ima OpenAPI Skill に接続し、ノートの検索、閲覧、作成、追記や、ナレッジベースの検索、閲覧、Web ページとコンテンツの追加ができます。認証情報はこの端末だけに保存されます。', configTitle:'Tencent ima に接続', configDescription:'認証情報はこの端末だけに保存され、IMA OpenAPI Skill の有効化にのみ使用されます。', configDocLabel:'Client ID / API Key を取得', welcomeQueries:['ima のナレッジベースを検索','ima のノート一覧を表示','この内容から ima ノートを作成','ima のナレッジベースで製品案を検索'] },
          tmeet:{ title:'Tencent Meeting', subtitle:'本人として会議、録画、議事録、参加レポートを管理', type:'CLI + 公式 Skill', latency:'クラウド', desc:'Tencent Meeting 公式 CLI と Skill に接続し、会議の作成、検索、変更、キャンセルや、参加レポート、録画、文字起こし、AI 議事録の取得ができます。接続すると認証ページが開き、QR コードでログインします。', welcomeQueries:['Tencent Meeting を作成','Tencent Meeting の録画を検索','最近の会議の AI 議事録を表示','Tencent Meeting の参加者を確認'] },
        } },
        uiPet: { waiting:'入力が必要', failed:'問題が発生', review:'確認できます', running:'処理中', sendFailed:'送信失敗', noMain:'メインウィンドウに接続できません', scheduledDone:'定期タスク完了', done:'完了', reply:'返信', collapseReply:'返信を閉じる', expandReply:'返信を展開', collapse:'閉じる', expand:'展開', replyPlaceholder:'返信を入力…', sendReply:'返信を送信', back:'PINVOU に戻る', ready:n=>`${n} の準備ができました`, backHint:'クリックして PINVOU に戻る', drag:n=>`クリックして PINVOU に戻る、${n} をドラッグして移動`, openScheduled:n=>`定期タスク「${n}」の今回の実行を開く`, closeScheduled:'定期タスク完了通知を閉じる', openChat:n=>`${n} の会話を開く`, closeNotice:n=>`${n} の通知を閉じる`, replyTo:n=>`${n} に返信`, expandActivities:n=>`${n} 件のアクティビティを展開`, collapseActivities:'アクティビティカードを閉じる', expandActivity:'アクティビティを展開', collapseActivity:'アクティビティを閉じる', loadFailed:'コンパニオンの読み込みに失敗', retry:'クリックして再試行', hide:'コンパニオンを非表示' },
        uiWebConnection: { idle:['遠隔操作を準備中','ブラウザー接続を初期化中…'], connecting:['デスクトップに接続中','中断時は自動再接続し、未確認の操作は重複実行しません。'], desktop_offline:['デスクトップはオフラインです','このページを開いたままにすると、復帰後に自動再接続します。'], credentials_missing:['リンクが不完全です','デスクトップで遠隔操作を有効にし、完全なリンクを貼り付けてください。'], denied:['アクセスできません','リンクが無効または更新済みです。デスクトップから新しいリンクをコピーしてください。'], revoked:['アクセス停止','デスクトップがこの遠隔操作リンクを停止しました。'], replaced:['別のブラウザーが引き継ぎました','同時に利用できるブラウザーは 1 つです。再取得するにはページを更新してください。'], incompatible_desktop:['デスクトップのバージョンが非互換','デスクトップアプリを更新してからリンクを開き直してください。'], error:['接続エラー','遠隔操作は再接続を続けます。'] },
        uiConversation: conversationJa,
        uiComputerUse: {
          settingsSection:'コンピュータ操作',
          settingsToggle:'コンピュータ操作（アシスタントによる画面の確認と操作を許可）',
          settingsHint:'有効にすると、アシスタントはスクリーンショットの撮影とマウス・キーボードの操作ができ、誤操作のリスクがあります。各セッションで最初の操作の前に再度同意を求め、重要な操作は都度確認が必要です。',
          platformUnsupportedHint:'このプラットフォームにはコンピュータ操作のバックエンドがないため、この機能は利用できません。',
          settingsStoppedHint:'コンピュータ操作は停止中です。オフにしてから再度オンにすると、アシスタントの操作を再開できます。',
          settingsVirtualToggle:'隔離された仮想ディスプレイを優先',
          settingsVirtualHint:'可能な場合、アシスタントはあなたの画面には表示されない隔離された仮想ディスプレイ内で作業し、実際のデスクトップには触れません。',
          virtualStateReady:'隔離ディスプレイを利用できます——アシスタントは隔離ディスプレイ内で作業し、あなたのマウスとキーボードには影響しません。',
          virtualStateActive:'セッションが隔離された仮想ディスプレイ内で有効です。',
          virtualStateUnavailableLead:'このシステムでは隔離ディスプレイを利用できません：',
          virtualStateDisabled:'オフ——アシスタントは実際の画面を使用します。',
          virtualStatePhysicalLive:'現在、セッションがあなたの実際の画面を使用しています。',
          virtualStatePhysicalNextVirtual:'新しいセッションは隔離ディスプレイを使用します。',
          virtualNoteWindows:'Windows の仮想ディスプレイはヘッドレスセッションです。アプリによっては描画品質（フォントやGPUエフェクト）が低下する場合があります。システム ブローカー経由で起動されたアプリが実際のウィンドウをあなたの画面に表示し、実行し続けることがあります。ヘッドレスデスクトップはあなたの本物のクリップボードを共有します。「停止」を押すか権限を取り消すと、アシスタントがそこで開いたアプリは直ちに終了します——保存されていない作業は失われます——ディスプレイ内の残りのプロセスはセッションを完全に閉じたときにのみ終了します。キーボード入力はメッセージレベルで、シェルが管理するショートカット（Alt+Tab など）やダイアログの Enter/Tab は反映されません。',
          virtualNoteMacos:'macOS での隔離仮想ディスプレイは実験的な機能です。アシスタントが開いたアプリはまずあなたのセッションで起動し、できる限り隔離ディスプレイ内へ移動されます（最前面のウィンドウのみ）。アクセシビリティ権限がない場合、そのウィンドウはデスクトップに表示されたままになることがあり、ウィンドウが見つからないアプリはデスクトップに取り残されて操作できなくなり、セッション終了後もアプリは動作し続けます。まれにディスプレイがミラーセットに参加した場合、キャプチャにあなたのデスクトップが映り込んだり、アシスタントの内容があなたの画面に表示されたりすることがあります（解除されるまで）。他のディスプレイの隣に配置する際、メインディスプレイが画面の左上へ移動されることがあります（ログアウトまで継続。その位置に既にディスプレイがある場合は移動されません）。配置は常に重なりがないか検証されます。このディスプレイはこのアカウントのクリップボードを実際のデスクトップと共有します（ペーストボードはディスプレイ単位ではなくログインセッション単位）：アシスタントが開いたアプリ内でコピー・カットした内容は実際のクリップボードに届き、あなたのクリップボードの内容はセッション内のアプリに届きます。ディスプレイは、アシスタントがセッション内で最初の操作を実行した時点で作成・配置されます——スクリーンショットに確認ダイアログは不要で、入力操作は同意ダイアログに答える前にディスプレイを作成します——そのため、この要求を拒否した場合でも配置が適用されていることがあり、ログアウトまで継続します。画面収録権限は通常のキャプチャと共有されます（最近の macOS では定期的に再確認を求められます）。停止を押してもディスプレイ内で開いたアプリは終了しません。また、このアプリがクリックやドラッグの途中で終了すると、その押下が対象アプリ内で押されたままになることがあります。新しいディスプレイに対して macOS が「画面をミラーリング」の確認を表示することがあります：セッションはしばらく待機するので、コントロールセンター → 画面をミラーリングでこのディスプレイに「拡張」を選択してください（選択が記憶されている場合はシステム設定 → ディスプレイから変更できます）。確認を見逃した場合は新しいセッションで再度選択できます。同時実行セッションは仮想ディスプレイ識別（最大 4 つ）のプールを共有し、使い切った場合はこのアプリを終了するとすべて解放されます。開始が拒否された場合は新しいセッションで復旧します。',
          virtualNoteLinux:'仮想ディスプレイはローカルの Xvfb サーバーで動作します。一般的なツールキットを経由せず raw Wayland を直接使うアプリは、まれにあなたの画面にウィンドウを表示する可能性があります。「停止」を押すと、開いたアプリを即座にプロセスグループごと終了させます。アプリ内の未保存の作業は失われます。',
          virtualNoteUnknownPlatform:'このプラットフォームの分離に関する制限を検証できなかったため、その仮想ディスプレイスタックの注記を表示できません。分離されたディスプレイには、ここに記載されていない制限がある可能性があります。',
          permTitle:'macOSのシステム権限',
          permScreenRecording:'画面収録（スクリーンショット）',
          permAccessibility:'アクセシビリティ（マウスとキーボード操作）',
          permGranted:'許可済み',
          permNotGranted:'未許可',
          permRequest:'システム許可ダイアログを開く',
          permRestartHint:'システム権限は新しく起動したプロセスにのみ反映されます。許可後はアプリを完全に終了して再度起動してください。',
          bannerTitle:'アシスタントがコンピュータを操作中です',
          bannerTitleVirtual:'アシスタントは隔離された仮想ディスプレイ内で作業しています',
          bannerNote:'アシスタントは画面を確認し、マウスとキーボードを操作できます。いつでも停止できます。',
          bannerNoteVirtual:'アシスタントは隔離された仮想ディスプレイを確認・操作しています。あなたのマウスとキーボードには影響しません。',
          bannerStop:'操作を停止',
          grantTitle:'アシスタントがコンピュータの操作を求めています',
          grantTitleVirtual:'アシスタントが隔離された仮想ディスプレイを求めています',
          grantDesc:'許可すると、このセッションでアシスタントが画面を確認し、マウスとキーボードを操作できます。現在のタスクを信頼できる場合のみ許可してください。重要な操作は原則として一つずつ確認を求めますが、確認はベストエフォートであり、判定できない対象の操作は確認なしで実行されます。',
          grantDescVirtual:'許可すると、アシスタントはあなたの画面には表示されない隔離された仮想ディスプレイ内で作業し、このセッションであなた自身のデスクトップ、マウス、キーボードには影響しません。Windows の隠しデスクトップ スタックでは構造クエリが実際の UI ツリーを返すため、重要な操作対象では操作ごとの確認が発生することがあります。読み取れないスタックは検査不能と正直に報告し、確認なしで実行します、アシスタントがそこで起動するアプリはあなたのアカウントの通常のファイル・ネットワーク、およびオーディオ/カメラの権限で動作します。現在のタスクを信頼できる場合のみ許可してください。',
          grantMacCaveat:'このMacでは、アシスタントが開いたアプリはまずあなたのセッションで起動し、できる限り隔離ディスプレイ内へ移動されます（最前面のウィンドウのみ）。アクセシビリティ権限がない場合、そのウィンドウはデスクトップに表示されたままになることがあり、ウィンドウが見つからないアプリはデスクトップに取り残されて操作できなくなり、セッション終了後もこれらのアプリは実行し続けます。まれにディスプレイがミラーセットに参加した場合、キャプチャにあなたのデスクトップが映り込んだり、アシスタントの内容があなたの画面に表示されたりすることがあります（解除されるまで）。他のディスプレイの隣に配置する際、メインディスプレイが画面の左上へ移動されることがあります（ログアウトまで継続。その位置に既にディスプレイがある場合は移動されません）。配置は常に重なりがないか検証されます。このディスプレイもこのアカウントのクリップボードを実際のデスクトップと共有します（ペーストボードはディスプレイ単位ではなくログインセッション単位）：アシスタントが開いたアプリ内でコピー・カットした内容は実際のクリップボードに届き、あなたのクリップボードの内容はセッション内のアプリに届きます。ディスプレイの作成と配置は、アシスタントがセッション内で最初の操作を実行した時点で行われます——スクリーンショットにダイアログは不要で、入力操作はこのダイアログに答える前にディスプレイを作成します——そのため、この要求を拒否した場合でも配置が適用されていることがあり、ログアウトまで継続します。停止を押してもディスプレイ内で開いたアプリは終了しません。また、このアプリがクリックやドラッグの途中で終了すると、その押下が対象アプリ内で押されたままになることがあります。新しいディスプレイに対して macOS が「画面をミラーリング」の確認を表示することがあります：セッションはしばらく待機するので、コントロールセンター → 画面をミラーリングでこのディスプレイに「拡張」を選択してください（選択が記憶されている場合はシステム設定 → ディスプレイから変更できます）。確認を見逃した場合は新しいセッションで再度選択できます。同時実行セッションは仮想ディスプレイ識別（最大 4 つ）のプールを共有し、使い切った場合はこのアプリを終了するとすべて解放されます。開始が拒否された場合は新しいセッションで復旧します。',
          grantLinuxCaveat:'Linux では、一般的なツールキットを経由せず raw Wayland を直接使うアプリは、まれにあなたの画面にウィンドウを表示する可能性があります。「停止」を押すと、開いたアプリを即座にプロセスグループごと終了させます（猶予はありません）。アプリ内の未保存の作業は失われます。',
          grantWindowsCaveat:'Windows では、システム ブローカー（例：ストアアプリのスタブ）経由で起動したアプリが、実際のウィンドウをあなたの画面に表示し、セッション終了後も実行し続けることがあります。ヘッドレスデスクトップはあなたの本物のクリップボードも共有します。「停止」を押すか権限を取り消すと、アシスタントがそこで開いたアプリは直ちに終了します（猶予期間はありません）——保存されていない作業は失われます。起動されたアプリ自体は直ちに終了し、それらのアプリが派生した子プロセスはセッションを完全に閉じたときにのみ回収されます（ディスプレイのクリーンアップジョブがその時に回収します）——システム ブローカーを経由して脱出したアプリだけが、セッション終了後も実行し続けます。キーボード入力もメッセージレベルで、シェルが管理するショートカット（Alt+Tab など）やダイアログの Enter/Tab は反映されません。',
          grantUnknownPlatformCaveat:'このプラットフォームの分離の限界を確認できませんでした——アシスタントがそこで開いたアプリが、あなたの画面に表示されることがあります。',
          grantAllow:'このセッションの操作を許可',
          grantDeny:'拒否',
          confirmTitle:'この操作を確認',
          confirmActionLabel:'操作',
          unreadableTarget:'（読み取れる対象がありません）',
          confirmElementLabel:'対象要素',
          confirmTargetVirtual:'対象：隔離された仮想ディスプレイ',
          confirmTargetPhysical:'対象：あなたの画面',
          confirmOnce:'今回のみ許可',
          confirmDeny:'拒否',
          fullTextWarning:'アシスタントはこのテキストをそのまま入力します。',
          textTooLongToPreview:'テキストが長すぎるため、全文をプレビューできません',
          buttonName:{ left:'左', right:'右', middle:'中' },
          confirmClick1:'クリック', confirmClick2:'ダブルクリック', confirmClick3:'トリプルクリック',
          confirmClick:(button, verb)=>`${button}${verb}`,
          confirmClickAt:(button, verb, point)=>`${point} で${button}${verb}`,
          confirmTypeCount:count=>`${count} 文字を入力`,
          confirmKeyChord:chord=>`${chord} を押す`,
          confirmHoldKey:(chord, ms)=>`${chord} を ${ms} ミリ秒押し続ける`,
          confirmKeyChordMasked:(chord, count)=>chord?`${chord} + マスクされた${count}文字を押す`:`マスクされた${count}文字を押す`,
          confirmHoldKeyMasked:(chord, count, ms)=>chord?`${chord} + マスクされた${count}文字を ${ms} ミリ秒押し続ける`:`マスクされた${count}文字を ${ms} ミリ秒押し続ける`,
          confirmDrag:(from, to)=>`${from} から ${to} までドラッグ`,
          confirmMouseDown:button=>`${button}ボタンを押し続ける`,
          confirmMouseUp:button=>`${button}ボタンを離す`,
          screenshotCaption:'スクリーンショット',
          screenshotLoading:'スクリーンショットを読み込み中…',
          actionFailed:e=>`操作に失敗しました：${e}`,
        },
        uiMultiAgent: {
          toggleLabel:'スワームモード',
          toggleHint:'この会話からサブエージェントへ委任できるようにする（スワーム協働）。オンの間、高度な設定のサブエージェント上限は無視されます。オフにするとエンジンを解放し、実行中のサブエージェントをキャンセルします',
          spawnedAgentsRow:count=>`品悟が ${count} 体のエージェントを生成しました`,
          spawnedAgentsRowHint:'クリックでサブエージェント一覧を表示',
          runningAgentsTitle:'実行中のエージェント',
          runningAgentsCount:count=>`${count} 件を実行中`,
          runningAgentsCollapse:'実行中のエージェントを折りたたむ', runningAgentsExpand:'実行中のエージェントを展開',
          drawerTitle:role=>`サブエージェント · ${role}`, close:'閉じる', loadingTranscript:'会話を読み込み中…',
          emptyTranscript:'保存済みの会話はまだありません。サブエージェントが起動直後の可能性があります。',
          panelResize:'パネル幅を調整', panelResizeHint:'ドラッグで幅を調整、ダブルクリックで初期値に戻す',
          agentCard:{ working:'作業中', completed:'完了', failed:'失敗', spawnFailed:'派遣失敗', interrupted:'中断', cancelled:'キャンセル済み' },
          agentsListTitle:'サブエージェント', agentsEmpty:'この会話ではまだサブエージェントを派遣していません。', backToAgents:'サブエージェント一覧へ戻る',
          agentsListSummary:(roots,total)=>roots === total ? `合計 ${total}` : `直属 ${roots} · 合計 ${total}`,
          childAgentCount:count=>`下位 ${count} 件`, expandChildren:name=>`${name} の下位を展開`, collapseChildren:name=>`${name} の下位を折りたたむ`,
          coordinationRow:action=>`連携 · ${action}`,
          roleCards:{ scout:'調査エキスパート', manager:'計画エキスパート', builder:'実行エキスパート', reviewer:'レビューエキスパート', general:'汎用エキスパート' },
          blockedTag:'ブロック', pendingTag:'待機中',
          agentPending:'このサブエージェントは待機/起動中で、まだ会話記録がありません。',
          agentNoTranscript:error=>error ? `会話記録を作成する前にサブエージェントが終了しました: ${error}` : 'サブエージェントは終了しましたが、会話記録は作成されませんでした。',
          showEarlierTranscript:count=>`以前の実行記録を ${count} 件表示`,
          listReadFailed:'⚠️ サブエージェント一覧の読み込みに失敗しました。自動的に再試行しています…',
          webActionHint:'スワーム会話は Web では読み取り専用です。この操作はデスクトップで行ってください。',
          transcriptReadFailed:'⚠️ 会話記録の読み込みに失敗しました。自動的に再試行しています…',
        },
        uiAuxChat: {
          openLabel:'補助チャット',
          panelTitle:'補助チャット',
          landingHint:'この会話はメインタスクから独立しています。ここでの質問と回答はメインタスクの実行やコンテキストに影響しません。',
          emptyState:'まだ内容がありません。補助セッションに質問して、別個の会話を始めましょう。',
          inputPlaceholder:'質問を入力。Enter で送信、Shift+Enter で改行',
          send:'送信',
          busyHint:'補助セッションが応答中です。しばらくお待ちください…',
          bindingHint:'補助セッションを準備しています…',
          sendingHint:'送信中…',
          newTopic:'新しい話題',
          newTopicConfirm:'もう一度クリックで確定：現在の補助会話を破棄して新しい話題を始めます',
          newTopicConfirmShort:'もう一度クリックで確定',
          sendFailed:'送信に失敗しました。もう一度お試しください。',
          ensureFailed:'補助セッションの初期化に失敗しました。新しい話題でやり直すか、しばらくしてからもう一度お試しください。',
          discardFailed:'補助チャットの再開に失敗しました。以前の会話は破棄された可能性があります。タスクを切り替えるかパネルを開き直すと再読み込みされます。または「新しい話題」を再試行してください。',
          close:'閉じる',
          quoteAction:'補助チャットに引用',
          quoteChipCount:count=>`${count} 件の会話内容を引用しました`,
          quoteRemove:'この引用を削除',
          quoteLimitSingle:'1 回の選択は最大 8,000 文字です',
          quoteLimitCount:'同時に引用できるのは 8 件までです',
          quoteLimitTotal:'引用の合計は 16,000 文字を超えられません',
          quoteDuplicate:'この内容はすでに引用リストにあります。重複して追加されません',
        },
        uiHomeMode: { work:'作業', code:'コード', providerSettings:'プロバイダー設定' },
        uiAttachments: { parsing:'解析中', failed:'失敗', remove:name=>`添付ファイル ${name} を削除`, dropRelease:'ドロップして添付', dropWebTitle:'あらゆる内容を追加', dropWebHint:'ファイルをここにドロップして会話に追加できます', fileTooLarge:mb=>`ファイルが添付上限の ${mb} MB を超えているため追加できません`, archiveTooManyEntries:'圧縮ファイルに 200 件を超える項目が含まれているため追加できません', archiveExpandedTooLarge:'展開後のサイズが 100 MB を超えるため追加できません', archiveUnsafeEntry:'圧縮ファイルに安全でないリンクまたはパスが含まれているため追加できません' },
        uiCodex: codexJa,
        uiAcpProviders: acpProvidersJa,
        uiProjects: { convertToProject:'プロジェクトに変換', projectNamePlaceholder:'プロジェクト名', renameProject:'プロジェクトの名前を変更', deleteProject:'プロジェクトを削除', deleteConfirmLabel:'このプロジェクトを削除しますか？', deleteProjectHint:'会話は削除されず、未分類に戻ります', moveToProject:'プロジェクトへ移動…', moveToUngrouped:'未分類へ移動', alreadyUngrouped:'未分類です', folderUnavailable:'フォルダー利用不可', rebindFolder:'再バインド', moveConfirmTitle:'このプロジェクトへ会話を移動しますか？', moveConfirmBody:(project, folder)=>`会話は「${project}」に移動します。フォルダー ${folder} はプロジェクトに追加されず、会話のみが整理されます。`, moveConfirm:'移動', searchPlaceholder:'プロジェクトを検索', noProjects:'プロジェクトはまだありません', currentProject:'現在のプロジェクト', movedNotice:'会話を移動しました', movedNoticeWithFolder:folder=>`会話を移動し、フォルダー ${folder} をプロジェクトに追加しました（この会話のアクセス範囲は変わりません）`, noMatchProject:'一致するプロジェクトがありません', opFailed:'プロジェクト操作に失敗しました' , manageFolders:'フォルダーを管理', newSessionHere:'新しい会話', rebindTitle:'プロジェクトフォルダーを再バインド', rebindConfirm:'移動して再バインド', rebindSessionsHint:()=>'このフォルダー配下のすべての会話が新しいディレクトリに切り替わります', rebindSuccess:n=>`${n} 件の会話を再バインドしました`, rebindUpToDate:'再バインドが必要な会話はありませんでした', rebindOldExistsWarn:'元のフォルダーがまだ存在します。切り替えると 2 か所が別々のディレクトリを指します。続行しますか？', rebindPartial:(ok, failed)=>`${ok} 件を再バインドし、${failed} 件が失敗しました。残りは再試行できます`, rebindBusyAfter:n=>`${n} 件の会話が再バインド中に新しいターンを開始しました。異常があればアイドル後に再試行してください`  , rebindCarryoverPending:n=>`${n} 件の会話は移行されましたが、ランタイムをまだ切り替えられていません。アイドル後に再試行してください`, rebindRetryRemaining:'残りを再試行', rebindFailedSessions:'失敗した会話', rebindInProgress:'別のフォルダー再バインドが実行中です' , rebindBusyHint:'これらのセッションはターン実行中です。アイドルになってから再試行してください', rebindToRoot:'ファイルシステムのルートは指定できません。通常のフォルダーを選択してください', rebindToNested:'新しいフォルダーと元のフォルダーは相互に入れ子にできません', rebindToUnusable:'選択したフォルダーは使用できません。別のフォルダーを選択してください', rebindRootsConflict:'そのフォルダーはプロジェクト自身のフォルダーと入れ子になります。既存フォルダーの外側を選択してください' , rebindRootsPersist:'再バインド結果をディスクに保存できませんでした。空き容量と権限を確認して再試行してください' , rebindRuntimeStarting:'エージェントのプロセスが起動中のため、セッションの状態を確認できませんでした。しばらくしてから再試行してください' , rebindLegacyTableUnsynced:'何も移動されていません：セッション記録の同期に失敗しました。フォルダーを書き込み可能にしてから再試行してください' , rebindLegacyTableCorrupt:'何も移動されていません：従来のセッションテーブルが壊れています。修復または削除してから再試行してください', rebindRootsExpand:'すべての失効フォルダーを表示', rebindRootsCollapse:'最初の失効フォルダーのみ表示' },
        uiKeychain: { accessibleFolders:n=>`アクセス可能な ${n} 個のフォルダー`, accessibleFoldersRecorded:n=>`記録済みのフォルダー ${n} 件（現在有効なのは主フォルダーのみ）`, primaryBadge:'主', unknownDirectory:'不明なディレクトリ', alignAction:'プロジェクトに合わせる', alignActionDesc:'この会話のアクセス可能フォルダーをプロジェクトの現在のセットに更新します（次のターンから有効）', alignActionDescRecorded:'この会話に記録されたフォルダーセットを更新します（追加ルートはまだ外部エージェントに届かず、主フォルダーのみ有効）', alignDone:'プロジェクトに合わせました', alignNoChange:'すでに最新です', alignNoProject:'このセッションはフォルダーを持つプロジェクトに属していないため、整列できません', alignNoWorkspace:'一時チャットにはバインドされたワークスペースがないため、整列できません', alignBusy:'現在のターン終了後に再試行してください', alignWriteSkipped:'ディスクは変更されていません（書き込みが反映されず）。実行中のセッションは中断していないため、再試行できます', alignPushDeferred:'プロジェクトに合わせました。実行中のエンジンは再起動まで以前のフォルダーセットを使います', alignSidecarStale:'整列しましたが、このセッションのディスク上のコピーを更新できませんでした。インデックスが失われた場合、整列前のフォルダーセットが一時的に復帰する可能性があります', alignFailed:'プロジェクトに合わせる操作に失敗しました' },
        uiManageFolders: { title:'フォルダーを管理', renameHint:'クリックでプロジェクト名を変更', emptyRoots:'このプロジェクトにはフォルダーがありません（ラベルのみ）', primaryBadge:'主', setPrimaryHint:'主フォルダーに設定', removeAction:'削除', removeConfirm:'削除', removeConfirmBody:'進行中の会話は終了までこのフォルダーへのアクセスを保持し、セッションを削除するまでキーチェーンにフォルダーが残り、再起動後も有効です。今後の新しい会話には付与されません。明示的に整理された会話はそのまま。自動グループの会話は未分類に移動します。同じフォルダーが他のプロジェクトからも参照されている場合、その会話はそれらのプロジェクトにグループ化されたままです。', removePrimaryBlocked:'これは主フォルダーです：先に別のフォルダーを主に設定してから削除してください。', addAction:'フォルダーを追加…', addDuplicate:'このフォルダーはすでにプロジェクトにあります', addNested:'このフォルダーはプロジェクトの既存フォルダーの内側、またはその上位にあります。1 つのプロジェクト内でフォルダーを入れ子にはできません', addNoticeRestricted:'追加後、このプロジェクトの新しい会話はこのフォルダーにアクセスできます', addNoticeVisibility:'追加後、新しい会話ではこのフォルダーがプロジェクトに属することがモデルに伝わります', addNoticeRestrictedRecorded:'追加後、このプロジェクトの新しい会話はこのフォルダーを記録します（追加ルートはまだサードパーティエージェントに届かず、主フォルダーのみ有効です）', addNoticeVisibilityRecorded:'追加後、このフォルダーはプロジェクトの新しい会話とともに記録されます（現在は主フォルダーのみエージェントに届きます）', exclusionSection:'自動プロジェクト化を除外するフォルダー', neverMaterializeAction:'自動プロジェクト化を停止', neverMaterializeHint:'このフォルダーを除外リストに追加します：今後自動でプロジェクト化されません（このプロジェクトと既存の会話には影響しません）', revokeExclusion:'取り消す', exclusionDone:'除外リストを更新しました' },
        uiWorkspacePicker: { title:'ワークスペースを選択', searchPlaceholder:'プロジェクトやパスを検索', empty:'プロジェクトはまだありません。フォルダーを参照するか、一時チャットを開始できます', noMatch:'一致するプロジェクトがありません', multiRootSummary:(n, primary)=>`${n} 個のフォルダー · 主：${primary}`, primaryRootBadge:'主', noticeRestricted:n=>`この会話は ${n} 個のフォルダーにアクセスできます`, noticeVisibility:n=>`この ${n} 個のフォルダーがこの会話に関連していることがモデルに伝わります`, noticeRestrictedRecorded:n=>`${n} 個のフォルダーを記録します（現在有効なのは主フォルダーのみ）`, noticeVisibilityRecorded:n=>`この ${n} 個のフォルダーを会話に記録します（現在有効なのは主フォルダーのみ）`, temporary:'一時チャット', temporaryDesc:'ディレクトリに紐付けません', browse:'他のフォルダーを参照…', browseDesc:'選択したフォルダーを起点に新しい会話を開始', excludedTitle:'このフォルダーの自動プロジェクト化はオフです', excludedBody:name=>`「${name}」は除外リストに入っているため、自動でプロジェクト化されません。より広いプロジェクトがルート一致で会話を自動整理する可能性はあります。このフォルダーで通常の会話を始めることはできます。`, excludedProceed:'それでもこのフォルダーで開始', unknownDirectory:'不明なディレクトリ', assignmentDegradedNotice:'フォルダーは記録されましたが、明示的なプロジェクト割り当てを保存できませんでした——この会話は当面ディレクトリ別に自動グループ化されます' },
        uiCodexWorkspace: { changes:{added:'追加',modified:'変更',deleted:'削除',renamed:'名前変更',copied:'コピー',conflict:'競合',untracked:'未追跡',unknown:'ファイル'}, origins:{session:'このセッション',preexisting:'セッション前から存在',preexisting_modified:'セッション前から存在 · このセッションで変更',unknown:'出所未記録'}, addedPath:path=>`${path} を追加済み`, addPath:path=>`${path} を会話に追加`, added:'会話に追加済み', add:'会話に追加',  copyPath:'相対パスをコピー', reveal:'ファイルマネージャーで表示', open:'システムアプリで開く', reading:'読み込み中…', noDiff:'表示できるテキスト差分はありません', unsupported:'このファイルは内蔵プレビューに対応していません。', openHint:'システムアプリで開くことができます。', truncated:'内容が大きいため、先頭部分のみ表示しています。', title:'ワークスペース', temporary:'一時ワークスペース', refresh:'ワークスペースを更新', close:'ワークスペースを閉じる', files:'ファイル', changed:'変更', search:'ファイルを検索', noFiles:'一致するファイルはありません', noBaseline:'この古いセッションには作成時の基準がないため、このセッションによる変更かどうか判定できません。', branch:'ブランチ', staged:'ステージ済み', noChanges:'ワークスペースに変更はありません', copyContent:'内容をコピー', copied:'コピーしました', closeViewer:'プレビューを閉じる', loadFailed:'ファイルの読み込みに失敗しました', resizeWidth:'ビューアの幅を調整', resizeHeight:'ビューアの高さを調整', resizeCorner:'ビューアのサイズを調整、ダブルクリックで初期値に戻す', fontDecrease:'文字サイズを小さく', fontIncrease:'文字サイズを大きく', openInNewWindow:'コードリーダーで開く', diffSuffix:'(差分)', readerTitle:'コードリーダー', readerEmpty:'ワークスペースのファイルプレビューから「コードリーダーで開く」を選ぶと、ファイルがここにタブとして追加されます。', closeTab:'タブを閉じる', noSessionChanges:'セッションを作成すると、そのセッションによるプロジェクトの変更がここに表示されます。' },

        checkUpdate: '更新を確認', checking: '確認中…', upToDate: '最新バージョンです', updateCheckFailed: '確認に失敗しました', updateInstallFailed: '更新に失敗しました',
        newVersionFound: '新しいバージョンがあります', updateNotes: '更新内容',
        downloadInstall: 'ダウンロードしてインストール', downloading: 'ダウンロード中…', installing: 'インストール中…',
        downloadInstallRestart: '更新して再起動',
        cancel: 'キャンセル', cancelling: 'キャンセル中…',
        updateComplete: '更新が完了しました。再起動後に有効になります', restartNow: '今すぐ再起動',
        updateInstallerStarted: 'インストーラーを起動しました。アプリは自動終了します',
        
        depCheckTitle: '依存関係チェック', depChecking: '確認中…', depRecheck: '再チェック',
        depAllOk: 'すべての依存関係が準備済み', depMissingSuffix: ' 件の依存が不足（該当機能は利用不可）',
        depInstalling: 'インストール中…', depInstallBtn: 'インストール', depGoInstall: 'インストール', depInstallNote: '権限昇格して不足依存をインストール（ネットワークまたは apt ソースが必要）', depInstallNoteWindows: '不足モデルをダウンロードし、LibreOffice は winget で権限昇格してインストール（ネットワークが必要）', depInstallNoteMac: 'Homebrew で不足依存をインストール（ネットワークが必要、Homebrew 未導入なら brew.sh から先にインストール）',
        dep_pdf: 'PDF テキスト抽出', dep_office_modern: 'Office 文書（docx）', dep_office_legacy: '旧 Office / スライドと表計算',
        dep_ocr: '画像 / スキャン PDF の OCR', dep_archive: 'アーカイブ（zip/rar/7z）', dep_email: 'メール（.eml / .msg）', dep_voice_asr: 'ローカル音声認識',
        dep_voice_asr_model: '音声認識モデル（SenseVoice q8）', dep_knowledge_embedding_model: 'ナレッジ埋め込みモデル（bge-m3）',
        depHint_email_manual: '手動インストールが必要：ターミナルで `sudo cpan -i Email::Outlook::Message` を実行（Homebrew に formula はありません）。詳細: https://metacpan.org/pod/Email::Outlook::Message',
        communityQrAlt: 'Pinvou QQ グループの QR コード', communityChannelTag: '中国語 QQ コミュニティ', communityGroupName: 'pinvou-agent公式交流グループ',
        communityQrHint: 'モバイル QQ でスキャンするか、グループ番号をコピーして手動で検索してください。',
        communityGroupLabel: 'グループ番号', communityCopyGroup: 'グループ番号をコピー', communityCopied: 'グループ番号をコピーしました',
        communityDiscussions: 'GitHub Discussions',
        communitySupportNotice: 'QQ グループはコミュニティ交流用であり、公式サポートやチケット窓口ではありません。再現可能な問題はフィードバックから送信し、脆弱性の疑いがある情報はグループに投稿しないでください。',
        feedbackDesc: '問題や提案をスクリーンショットや短い動画付きで送信できます。',
         feedbackDialogTitle: 'フィードバック', feedbackType: '種類',
        feedbackIssue: '問題', feedbackSuggestion: '提案',
        feedbackSubject: 'タイトル', feedbackSubjectPh: '短い概要（任意）',
        feedbackBody: '内容', feedbackBodyPh: '状況、期待した結果、提案を入力してください',
        feedbackAttachments: '添付', feedbackAddAttachment: '画像または動画を追加', feedbackNoAttachments: '添付なし',
        feedbackAttachmentHint: 'png、jpg、jpeg、gif、webp、mp4、mov、webm に対応。最大 5 件。',
        feedbackPrivacy: '入力内容、選択した添付、非機密の環境概要を送信します。チャット履歴やキーは自動添付しません。',
        feedbackSubmit: '送信', feedbackSubmitting: '送信中…', feedbackSubmitted: '送信しました。ありがとうございます。',
        feedbackRetry: '再試行', feedbackCloseConfirm: '未送信の内容があります。閉じますか？', feedbackCloseAnyway: '閉じる',
        feedbackBodyRequired: '内容を入力してください。', feedbackUnsupportedFile: '対応していない添付形式です。',
        feedbackTooManyFiles: '添付は最大 5 件です。', feedbackPickUnavailable: 'ファイル選択を利用できません。',
        chatGreeting: 'こんにちは、今日は何をしましょうか？', artifacts: '成果物とコード', placeholder: 'PINVOU に質問またはコマンドを入力', disclaimer: 'PINVOU は不正確な情報を生成する可能性があります。必ずご確認ください。', ctxUsage: 'コンテキスト',
        compactNowTip: 'コンテキストを圧縮してセッションの記憶領域を空けます', compactingNow: '圧縮中…',
        chatInputLimitReached: n => `${n} 文字の上限に達しました。これ以上入力できません。`,
        searchPlaceholder: 'チャットを検索', searchNoResults: '一致するチャットがありません', searchDateAll: 'すべて',
        searchBatchManage: '一括選択', searchBatchDone: '完了', searchSelectAll: 'すべて選択', searchSelectedCount: n => `${n} 件を選択中`,
        searchArchivedEntry: '隠したタスク', searchArchivedEmpty: '隠したチャットはありません', searchRestore: '復元', searchArchivedAt: d => `${d} に隠しました`, searchPanelChats: 'チャット',
        // —— カードプール (cp*) ——
        
        
        
          
        
        cpNewCard: '新規カード', cpNewCardTitle: 'カスタムカードを手動で作成',
        cpLoading: 'カードプールを読み込み中…', cpLoadError: 'カードプールの読み込みに失敗しました',
        cpMyCards: 'マイカード', cpDept: '部門', 
        cpSearchPh: 'エキスパートを検索：名前 / 説明 / 部門',
        cpNoMatch: '該当するエキスパートがありません。条件を緩めてみてください',
         cpBadgeUser: 'カスタム', cpNoDesc: '（説明なし）',
        cpEdit: '✎ 編集',  
        cpUnequip: '外す', 
        cpShowMore: n => `さらに表示 (${n})`,
        cpCurrentChat: '現在の会話',
        cpToastDeleted: n => `削除しました: ${n}`, cpToastDelFailed: '削除に失敗しました',
        cpToastUnequipped: n => `外しました: ${n}`,
        cpToastEquipped: (target, n) => `「${target}」に装備しました: ${n}`,
        cpToastSaved: n => `保存しました: ${n}`, cpToastCreated: n => `作成しました: ${n}`,
        cpSavedTitle: 'カードプールに保存', cpSavedDesc: n => `「${n}」をカードに追加しました`, cpSavedLater: '後で', cpSavedView: '見る',
        cpFullBody: 'ペルソナ全文（装備時に一度だけ注入）',
        cpBodyLoading: 'ペルソナ本文を読み込み中…', cpBodyLoadFailed: '（本文の読み込みに失敗）',
        
        cpAll: 'すべて', cpEquipShort: '装備', cpDetailUnequip: '装備を外す', cpReqPh: '必須', cpMarkdownHint: 'Markdown 対応', cpDelThisConfirm: '削除を確認',
        cpEmptyHint: '別のキーワードを試すか、右上の + から新規作成してください。', cpMenuEdit: '編集',
        cpAICreate: 'AI 作成', bnrTitleHi: 'ワンタップで専門家カード生成', bnrStart: '作成を開始 →', bnrStep1: '要望を説明', bnrStep2: 'AI が生成', bnrStep3: 'カードプールへ',
        chooserRecommend: 'おすすめ', chooserAIDesc: '要望を伝えると AI がカードを生成', chooserManualTitle: '手動作成', chooserManualDesc: '名前とペルソナを自分で入力',
        bnrFaces: [['プロダクト','企画設計'],['ML エンジニア','AI モデル'],['グロース','成長運用'],['UI デザイナー','UI 設計'],['データ分析','分析']],
        cpEditCard: 'カードを編集',
        cpFieldName: '名前',  cpFieldDescPh: 'カードに表示されます。15 文字以内',
        cpFieldBody: 'ペルソナ本文', 
        
        cpBodyPh: '# ロール名\n\nあなたは...\n\n## 主な職責\n- ...\n\n## ワークフロー\n1. ...\n\n## 重要ルール\n- ...',
        cpErrName: 'カード名を入力してください', cpErrBody: 'ペルソナ本文を入力してください',
        cpErrSave: e => `保存に失敗しました: ${e}`,
         cpDelete: '削除', cpCancel: 'キャンセル', cpDeleteThis: 'このカードを削除',
        cpSaving: '保存中…', cpSaveEdit: '変更を保存', cpCreate: 'カードを作成',
         
        cpLanyardSwap: 'クリックで交代', cpLanyardRemove: '外す',
         cpDraftSaved: '保存済み', cpDraftSavedTitle: '同名のカスタムカードが既にあります',
        cpDraftView: '表示 / 保存', cpDraftViewTitle: '全文を確認してカードプールに保存',
        cpDesigning: '🃏 カードを設計中…',
        cpIntroTitle: 'どんな専門家カードにする？要望をそのまま教えてください。',
        cpEquipBubbleSys: 'システム',
        cpEquipBubbleTitle: n => `Boss がエキスパートカードを装備しました: ${n}`,
        cpDescLabel: '説明',
        cpEquipBubbleNote: '能力プロファイルを注入しました。AI はこのエキスパートの方法論でタスクを担当します。',
        cpTargetMarkTitle: '装備先 · カードプールで選んだエキスパートがこの会話に注入されます',
        riGenerating: '生成中…', riDelQ: '削除?', riDelConfirm: '削除を確認', riRename: '名前を変更', riPin: 'ピン留め', riUnpin: 'ピン留め解除', riOpenFolder: 'フォルダを開く', riAwaitingInput: 'あなたの入力を待っています', riMore: 'その他', riViewWorkspace: 'ワークスペースを表示',
        // —— チャット/グローバル chrome ——
        appTitle: 'PINVOU アシスタント', winMin: '最小化', winMax: '最大化', winClose: '閉じる',
        sidebarCollapse: 'サイドバーを折りたたむ', sidebarExpand: 'サイドバーを展開',
        
        queuedTag: '待機中', queuedCancel: '取り消し', queuedPrioritize: '次に送信', queuedEdit: '待機中のメッセージを編集',
        queuedUnconfirmed: '配信未確認', queuedUnconfirmedHint: '配信を確認できませんでした。編集・次に送信・取り消しを行うか、履歴を確認してから再送してください。',
        queuedSave: '保存', queuedEditCancel: '編集をキャンセル', queuedActionFailed: '操作を完了できませんでした。待機中のメッセージは変更されていません。後でもう一度お試しください。', queuedEmpty: 'メッセージを空にはできません', queuedEditInterrupted: 'キュー内のメッセージが保存前にキューから外れたため、編集内容は反映されませんでした',
        queueMsg: '現在の会話に送信', queueMsgTip: '生成中：テキストは可能ならこのターンに注入（不可時はキュー）、添付は常にキュー',
        interruptMsg: '割り込み送信', interruptMsgTip: '現在のAIタスクを中断して即座に送信',
        attachParsing: '解析中…', attachFailed: '失敗', attachProtectedLocation: 'ファイルの場所は保護されています', attachAdd: 'ファイルを添付',
        attachFromDevice: 'このデバイスからアップロード', attachFromHost: 'デスクトップから選択', attachUploading: pct => `アップロード中 ${pct}%`,
        attachmentOpen: '既定のアプリで開く', attachmentDownload: '添付ファイルをダウンロード', attachmentCopyAddress: 'パスをコピー',
        attachmentCopyName: 'ファイル名をコピー', attachmentReveal: 'ファイルマネージャーで表示',
        voiceStart: '音声入力', voiceStop: '録音を終了', voiceCancel: '音声入力をキャンセル', voiceCancelShort: 'キャンセル', voiceRetry: '再試行', voiceRetryAgain: 'もう一度試す',
        voiceRequesting: 'マイク権限を確認中…', voiceRecording: '録音中。もう一度押すと終了', voiceTranscribing: '音声を認識中…', voiceStopHint: 'もう一度 Alt（Option）で停止',
        voicePostprocessing: '音声テキストを整えています…', voiceTaskPostprocessing: '音声タスクを整理しています…',
        voiceCompleted: '音声テキストを追加しました',  voiceClose: '音声通知を閉じる', voiceGotoDeps: '依存関係チェックへ',
          voiceInputFailed: '音声入力に失敗しました',
        voiceEmptyResultTitle: '音声を認識できませんでした', voiceEmptyResultHint: 'マイクに近づくか、静かな場所でもう一度お試しください。',
         
        voiceEditPostprocessing: '現在の入力を編集しています…',  
        voiceEditPreviewTitle: '音声編集プレビュー',
        voiceEditOriginal: '元の文', voiceEditResult: '編集後', voiceEditApply: '変更を適用',
        voiceEditApplyAndSend: '適用して送信', voiceEditCancel: '編集をキャンセル',
        voiceIntroTitle: '音声入力の使い方',
        voiceIntroClose: '音声ショートカット案内を閉じる',
        voiceIntroShortcutLabel: 'ショートカット',
        voiceIntroComboLabel: 'テキストあり',
        voiceIntroModeLabel: 'モード',
        voiceIntroDictationMode: '音声入力',
        voiceIntroDictationSteps: ['Alt で録音開始', 'もう一度 Alt で録音終了', 'テキストを入力欄に挿入して編集できます'],
        voiceIntroTaskMode: '音声編集',
        voiceIntroTaskSteps: ['入力欄にテキストがある時に Alt で録音開始', 'もう一度 Alt で録音終了', '編集後のテキストを確認して送信できます（スマート整理のオンが必要。オフのときはこの操作で文字起こしのまま）'],
        voiceIntroTaskExampleLabel: '編集例',
        voiceIntroTaskExample: '「これを3つの要点にして、少し丁寧な表現にして。」',
        voiceIntroGotIt: '今は有効化せず続ける',
        voiceIntroDone: '了解',
        voiceIntroStart: '了解、音声入力を開始',
        voiceIntroEnable: '有効化して続ける',
        voiceShortcutEnableTitle: '音声ショートカットを有効化',
        composerTools: 'ツール', composerModelLabel: name => `モデル：${name}`,  composerConnected: '接続済み',     composerManageTools: 'ツール管理',
         composerModeNone: '利用可能なスキルなし',
        composerBuiltinAuto: '内蔵 · 自動', composerSkillInUse: '使用中', composerSkillAllDisabled: 'このセッション種別の全スキルがオフです。上で有効にできます',  composerReadonlySwitch: 'モードで制御され、手動で切り替え不可',
        composerProjectSkills: 'プロジェクトスキル', composerProjectSkillsDesc: 'プロジェクト内蔵スキルをスキャン', composerProjectSkillsWarning: 'プロジェクト内のスキルには悪意のある指示（プロンプトインジェクション）が含まれる可能性があります。信頼できるプロジェクトでのみ有効にしてください', composerProjectSkillsHelpTitle: 'プロジェクトスキルについて', composerProjectSkillsHelpBody: '有効にすると、プロジェクトに紐づくコードセッションがプロジェクト内の規約ディレクトリにあるスキルをスキャンし、モデルがそれらを読み込んで利用できるようになります。', composerProjectSkillsHelpDirsLabel: 'スキャン対象ディレクトリ（優先度の高い順）', composerProjectSkillsHelpDirs: '.agents/skills\n.pinvou/skills\nskills\n.opencode/skills\n.claude/skills\n.cursor/skills\n.codewhale/skills',
        resend: '再送信', editResend: '編集して再送信', messageSending: '送信中…', messageAccepted: '送信済み', messageFailed: '送信に失敗しました', messageOutcomeUnknown: '送信状態を確認できません。会話一覧を確認してください。', selectAllMsg: 'すべて選択', copyMsg: 'コピー', pasteMsg: '貼り付け', copied: 'コピー済み', backToBottom: '一番下へ',
        artifactLabel: '成果物', 
        toolRunning: '実行中...', toolDone: '完了', toolFailed: '失敗', shellCancelFailed: 'キャンセルに失敗しました',
        tsDone: '完了', tsInProgress: '進行中', tsPending: '未着手', tsLine: '行',
        receiptNote: '⋯ 出力が長いため冒頭のみ表示', receiptEmpty: '（出力が長いため省略）',
        listDirCount: n => `${n} 件`,
        grepHits: n => `${n} 件ヒット`, grepFiles: n => ` · ${n} ファイルを検索`, grepTruncated: ' · 切り捨て済み',
        shellStdoutTrunc: ' · stdout 切り捨て',
        todoProgress: pct => `進捗 ${pct}%`,
        planReady: '✨ プランができました', planEmpty: '（プランが空です）', planLabel: '📋 プラン', planTodos: '✅ 細分タスク',
        planNext: '次の一手：', planGo: '✅ これでいく', planEdit: '✏️ 直す', planDrop: '🚪 やめる', planRevisePrefill: 'プランを修正: ',
        
        stuckPlanPre: '⚠️ Plan モードで AI が', stuckPlanPost: 'を呼びましたがホワイトリストでブロックされました。Plan モードは議論専用です。選択肢は 2 つ:',
        handled: '処理済み',
        stuckReplan: '📋 AI にプランを出し直させる',
        stuckGoAuto: '続行 (Auto)', stuckGoYolo: '続行 (YOLO)',
        approvalTitle: '承認が必要なツール呼び出し', approvalIntent: 'モデルの意図',
        approvalAllow: '許可', approvalAllowSession: 'このセッションでは許可', approvalDeny: '拒否',
        approvalAllowed: '✅ 許可済み', approvalAllowedSession: '✅ このセッションでは許可済み', approvalDenied: '🚫 拒否済み', approvalSubmitting: '送信中…',
        approvalShowFullInput: '入力全文を表示',
        approvalOutcomeUnknown: '⚠️ 結果不明 - エンジンが後からこの決定を反映する可能性があります。セッションでの実際の結果を確認してください',
        // 品悟レビューカード。品/悟 の字はブランド表記として保持、周囲の文言は言語に追従。
        pvLoadingPin: 'Pinvou 品 · レビュー', pvLoadingWu: 'Pinvou 悟 · 発散補完',
        pvLoadingPinSub: '一つずつ照合し、問題を洗い出し中', pvLoadingWuSub: '完全性の観点を比較し、補強点を発散中',
        pvLoadingHint: isLocal => isLocal ? 'ローカルモデルが推論中です。通常 5〜30 秒、お待ちください…' : 'モデルが推論中です。思考型モデルは数分かかることもあります、お待ちください…',
        pvFail: '失敗：', pvSkipped: 'スキップ済み', pvPerspective: 'の視点', pvAlsoInvolves: '関連',
        pvVerdictPass: '✓ 合格・納品可能', pvFramework: '完全性フレームワーク', pvDims: '項目', pvSuggest: '提案 ', pvNeedsVerify: '要確認',
        pvActAdopt: '提案を採用', pvActAsk: 'AI に質問させる', pvActVerify: 'AI に確認させる', pvActConfirmed: '問題ないと確認',
        pvActModify: 'AI に修正させる', pvActAccept: '現状を受け入れる', pvActFill: '補う', pvActSkip: '今は補わない',
        pvHandToAi: n => `AI に任せる（${n} 件）`, pvSkip: 'スキップ', pvSkipTitle: '今回は処理せず、このカードをスキップ',
        pvBtnPinTitle: '品 · レビュー：成果物のリスク・抜け漏れ・要求とのズレを洗い出し、AI に修正させるか受け入れる',
        pvBtnWuTitle: '悟 · 発散：専門家視点で成果物に補える観点や新案を提示、選んだものをワンクリックで追加',
        pvBtnPinLabel: '品 · レビュー', pvBtnWuLabel: '悟 · 発散',
        cbTitle: '🛑 危険な操作をブロックしました', cbWant: 'AI が実行しようとしたコマンド：', cbWhy: 'ブロックした理由',
        cbNote: 'これはシステム標準の安全保護で、常時有効です。AI にこの種の危険な操作は許可されません。本当に必要なら、ご自身で手動実行してください。',
        cbTechShow: '技術詳細', cbTechHide: '技術詳細を閉じる', cbCmdUnknown: '（コマンド不明）',
        rsRoot: 'システムのルートを削除しようとしました——システム全体が壊れます',
        rsHome: 'ホームディレクトリを削除しようとしました——個人ファイルのほぼ全てがあり、復元できません',
        rsRecursive: 'フォルダごと再帰的に削除します。中身もすべて消え、復元できません',
        rsForce: '強制削除です。ゴミ箱に入らず、復元できません',
        rsForkbomb: 'システムリソースを一瞬で使い果たし、フリーズします',
        rsOverwrite: 'ディスクのデータを直接上書きします',
        rsFormat: 'ディスクをフォーマットし、データが全て消えます',
        rsDefault: 'このコマンドはファイルやシステムを壊す可能性があります',
        uiqTitle: '品悟には選択が必要です',
           uiSubmit: '送信',
        uiSubmitted: '✓ 送信済み', uiCancelled: '✕ キャンセル済み', uiSubmitting: '送信中…', uiSubmitFailed: e => `⚠️ 送信に失敗: ${e}`,
        apEmpty: '成果物はまだありません',   
         apMissing: 'ファイルが存在しないか削除されています', apReadFail: e => `読み込みに失敗: ${e}`,
          
        apTabList: '成果物', apTabPreview: 'プレビュー', apPreviewHint: '「成果物」タブでファイルを選んでください',
        apBtnOpen: '開く', apBtnLocate: '場所を開く', apLocLabel: '場所', apMtimeLabel: '更新日時', apLastMod: '更新',
        apConverting: 'プレビューを生成中…',  apUnsupported: 'この形式は埋め込みプレビュー非対応。下の「開く」をご利用ください',
        apKinds: { md:'Markdown', html:'HTML 文書', image:'画像', pdf:'PDF 文書', docx:'Office 文書', xlsx:'スプレッドシート', legacy_office:'Office 文書', text:'テキスト', binary:'ファイル' },
        apMdSaving: '保存中...', apMdDirty: '未保存', apMdSaveFailed: '保存に失敗',
        apMdExternalUpdateBlocked: 'ファイルは外部で更新されました。未保存の編集があるため自動上書きしませんでした。',
        apMdExternalRemovalBlocked: 'ファイルは外部で削除されました。未保存の編集はこのエディターに保持されています。内容をコピーするか、元のファイルを復元してください。',
        apMdAiEdit: 'AI 編集', apMdAiInstructionPlaceholder: 'どう編集しますか？',
        apMdComposerReplaceConfirm: 'AI 編集指示をチャット入力欄に入れます。既存の下書きは置き換わる可能性があります。続行しますか？',
        apMdAiPrompt: ({ path, selectedText, instruction, fence = '```' }) => `この Markdown 成果物の選択範囲を編集してください。\n\nファイルパス：${path}\n\n選択内容：\n${fence}markdown\n${selectedText}\n${fence}\n\n編集指示：\n${instruction}`,
        depts: { academic:'学術', design:'デザイン', engineering:'エンジニアリング', finance:'金融', 'game-development':'ゲーム開発', gis:'地理情報', hr:'人事', legal:'法務', marketing:'マーケティング', 'paid-media':'広告運用', product:'プロダクト', 'project-management':'プロジェクト管理', sales:'営業', security:'セキュリティ', 'spatial-computing':'空間コンピューティング', specialized:'専門', 'supply-chain':'サプライチェーン', support:'サポート', testing:'テスト', tool:'ツール' }
};

// ja 漏翻的 key 回落英文，避免新增文案后显示 undefined
export const dictJa = { ...dictEn, ...jaBase, tray: trayLabels };

dictJa.uiToolDetails.flow = {
  incomplete:name=>`${name} の接続が未完了`, connected:name=>`${name} に接続済み`, connecting:name=>`${name} に接続中`,
  cancel:'キャンセル', extracting:pct=>`展開中 ${pct}%`, elapsed:seconds=>`${seconds}秒経過`, installStarting:'オンラインインストール：開始中…', browserOpened:'ブラウザーのログインページを開きました',
  browserHint:'ブラウザーで QR コードを読み取り、確認してください。表示されない場合は再度開けます。', reopen:'再度開く', qrAlt:name=>`${name} QR コード`,
  authorizeStep:'2 / 2：QR コードで認証', registerStep:'1 / 2：QR コードでアプリを登録',
  scanLogin:name=>`${name} にログイン`, scanHint:name=>`${name} アプリで読み取り、確認`, userCode:'確認コード',
  openBrowser:'ブラウザーで開く ↗', connectionIncomplete:'接続が完了していません', close:'閉じる', retry:'再試行',
};

dictJa.uiToolDetails.actions = { connectedTmeet:'Tencent Meeting に接続しました', enabled:'接続しました。ツールスイッチはデフォルトでオンです。入力欄のツールリストで管理できます', disconnectedTmeet:'Tencent Meeting から切断しました', connectingIma:'Tencent ima に接続中', validatingIma:'OpenAPI 認証情報を確認しています…', connectedIma:'Tencent ima に接続しました', imaEnabled:'IMA に接続しました。ツールスイッチはデフォルトでオフです。入力欄のツールリストでオンにしてください。', imaFailed:'IMA の接続に失敗しました', imaSkillsFailed:err=>`IMA の接続は完了しませんでした：スキルはインストールされましたが、同意状態の保存に失敗したため、今回の接続はロールバックされました（再接続が必要です）。再接続後にスキルが既定で有効になる場合は、入力欄のツールリストから手動でオフにしてください：${err}`, disconnectedIma:'Tencent ima から切断しました', operationFailed:'操作に失敗しました。再試行してください' };

dictJa.uiToolDetails.tmeetSteps = [{key:'runtime',label:'ランタイムを準備',sub:'アプリ同梱の Node を使用'},{key:'cli',label:'接続コンポーネントをインストール',sub:'tmeet · 初回は約 40 秒'},{key:'qr',label:'ログイン',sub:'Tencent Meeting 認証ページ'}];

// Retained for parity with the private implementation this tree aligns with; it has
// no consumer in the public tree (the flow card always renders localized copy).
dictJa.uiToolDetails.showRawErrors = false;

Object.assign(dictJa.uiToolDetails.tools, {
  'app-automations':{ title:'定期タスク', subtitle:'デスクトップでタスクを管理。対象が曖昧なら確認', latency:'ローカル', desc:'デスクトップの Operate/Yolo チャットでタスクの作成、確認、名前・モデル・一時停止状態の変更ができます。削除対象が明確なら実行し、同名や曖昧な指示がある場合は先にユーザーに確認します。タスク定義のバックアップや取り消しはありません。プロンプトや予定の上書きは定期タスク画面で確認して保存します。結果カードと画面で結果を確認できます。無人実行では委任を無効化します。アプリの起動が必要です。Plan と CLI は非対応。ローカルツールです。無効化は settings.json の disabled_builtin_features に scheduled-task-automation を追加して再起動します（設定画面の切替は未実装）。', welcomeQueries:['毎日 8:30 に AI ニュースまとめの定期タスクを作成して','6 月 1 日 9:30 に一度リマインドして','朝のダイジェストを一時停止して','既存のタスクを一覧表示して'] },
  'session-reader':{ title:'セッション読み取り', subtitle:'この端末の他セッション履歴の読み取り、メッセージ送信、新規セッション作成', latency:'ローカル', desc:'AI がこの端末の他の Pinvou セッション履歴をページング付きの読み取り専用で参照できます：入力欄で @ セッションを参照すると、AI が必要に応じて内容を取得します。また、別のセッションへメッセージを送信者カードとして届け、送信者必須・予算ゲート付きで新しいセッションを作成できます（デフォルトでインストール。ローカルのセッションファイルのみを読み、ネットワーク接続もアップロードもなく、書き込み操作に逐次の確認ダイアログは表示されず、配信とセッション作成は監査ログに記録されます）。内蔵プラグインはアンインストールできません。セッション読み取りとセッション作成は内蔵機能スイッチでオフにできます。', welcomeQueries:['参照したセッションを要約して','前回のセッションはどこまで進んだ？'] },
  weather:{ title:'Amap 天気', subtitle:'Amap 地図のリアルタイム天気と多日予報', desc:'Amap Web サービス API で全国の都市のリアルタイム天気と今後数日の予報を照会します。自分の Amap Web サービス API Key を入力する必要があります。キーはこの端末のシステム認証情報にのみ保存されます。', configTitle:'Amap 天気 Key', configDescription:'Key はこの端末の認証情報にのみ保存され、mcp.json には書き込まれません。', configDocLabel:'Web サービス Key を作成', configFields:[{key:'AMAP_KEY', label:'API Key', helpText:'「Web サービス」タイプを選択してください。', placeholder:'Amap Web サービス Key を貼り付け'}], welcomeQueries:['杭州の今日の天気','北京は今週雨が降る？','上海の明日の服装'] },
  iwencai:{ title:'iWenCai（問財）', subtitle:'A 株相場、財務、銘柄スクリーニング、マクロ、ニュース', desc:'同花順問財（iWenCai）公式 API をベースに 12 の金融照会ツールを提供します。自分の問財 API Key を入力する必要があります。キーはこの端末のシステム認証情報にのみ保存されます。', configTitle:'問財 Key', configDescription:'Key はこの端末の認証情報にのみ保存され、mcp.json には書き込まれません。', configDocLabel:'問財 SkillHub を開く', configFields:[{key:'IWENCAI_API_KEY', label:'API Key', helpText:'公式 Skill の「インストール方法」からコピーしてください。', placeholder:'IWENCAI_API_KEY を貼り付け'}], welcomeQueries:['茅台の最新株価','今日の市況は？','PER 10 倍未満の銀行株','最近の利下げニュース'] },
  card3:{ title:'QQ メール API', subtitle:'スマートなメール送受信とスレッド要約', desc:'メールの送受信、検索、整理のための標準インターフェースを提供します。大規模モデルと組み合わせて、自然言語でのメール閲覧、長いスレッドの要約、フォルダーの自動アーカイブ管理が可能です。' },
  card5:{ title:'Lexiang ドキュメントコネクター', subtitle:'企業ナレッジドキュメントの全文検索', desc:'API で Lexiang ナレッジベースのドキュメントを検索、作成、管理できます。Markdown の一括インポート、タグによる整理、チームドキュメント更新のリアルタイム購読に対応します。' },
  'tencent-docs':{ title:'Tencent Docs MCP', subtitle:'公式リモート MCP：オンラインドキュメント・表・スライドの読み書きとコラボレーション', latency:'クラウド', desc:'Tencent Docs 公式リモート MCP（汎用ドキュメント + PPT/Word/Excel 個別編集の 4 サービス）に接続：本人アカウントでオンラインドキュメント、表計算、スライド、マインドマップ、スマートシートの作成・閲覧・編集、ナレッジベース空間とファイルの管理、ウェブクリップやローカルファイルのクラウドアップロードに対応します。インストール時に公式 Skill（シナリオルーティング + ツール API リファレンス）も自動設定されます。Tencent Docs 個人 Token（公式ページで QQ/WeChat の QR コードで取得）が必要です。Token はこの端末のシステム認証情報にのみ保存されます。', configTitle:'Tencent Docs に接続', configDescription:'Token はこの端末のシステム認証情報にのみ保存され、mcp.json に書き込まれず、会話にも入りません。', configDocLabel:'Tencent Docs の Token を取得', configFields:[{key:'TENCENT_DOCS_TOKEN', label:'個人 Token', helpText:'認証ページを開き、QQ または WeChat の QR コードでログイン後 Token をコピーしてください。Bearer プレフィックスは付けないでください。', placeholder:'Tencent Docs 個人 Token を貼り付け'}], welcomeQueries:['最近の Tencent Docs を一覧表示','この週報を Tencent スマートドキュメントとして作成','収支を記録するオンライン表計算を作成','この Tencent Docs の表計算を読んで分析'] },
  'wecom-bot':{ title:'WeCom グループボット', subtitle:'WeCom グループへメッセージと通知をプッシュ', latency:'クラウド', desc:'WeCom 公式グループボット webhook（メッセージ push API）に接続：AI がバインドされたグループへテキスト（@メンション可）、Markdown、ニュースカード、画像、ファイルをプッシュします。自分のグループボット Webhook Key を入力する必要があります。キーはこの端末のシステム認証情報にのみ保存されます。データは WeCom サーバーを経由します（任意のオンライン機能、opt-in）。', configTitle:'WeCom グループボット Key', configDescription:'Key はこの端末の認証情報にのみ保存され、mcp.json には書き込まれません。', configDocUrl:'https://developer.work.weixin.qq.com/document/path/91770', configDocLabel:'公式グループボットドキュメントを開く', configFields:[{key:'WECOM_BOT_KEY', label:'Webhook Key', helpText:'WeCom グループの右上「…」→ グループボット → ボットを追加し、webhook アドレスをコピーしてください。', placeholder:'ボット key または webhook アドレス全体を貼り付け'}], welcomeQueries:['今日の天気速報をグループに送って','今週の週報を Markdown に整理して WeCom グループへ','@全員：15 時の会議を忘れずに','このファイルを WeCom グループに送って'] },
  feishu:{ title:'Feishu (Lark)', subtitle:'本人として Feishu のドキュメント、カレンダー、Base、スプレッドシート、メッセージを操作', type:'CLI + 公式 Skill', latency:'クラウド', desc:'Feishu 公式 CLI と公式ドメイン Skill（MIT）に接続：AI が本人としてクラウドドキュメントの読み書き、カレンダーの確認・変更、Base（多次元表）とスプレッドシートの操作、メッセージの送受信、ナレッジベースとタスクの管理を行えます。「Feishu に接続」を押すとブラウザーでワンクリック認証。キー入力は不要です。データは Feishu クラウド OpenAPI を経由します（任意のオンライン機能、opt-in）。', welcomeQueries:['Feishu ドキュメントを読んで PPT を作成','Feishu ドキュメントを要約','今日の Feishu カレンダーを確認','Feishu の ToDo タスクを表示'] },
  wecom:{ title:'WeCom', subtitle:'本人として WeCom のメッセージ、メール、ドキュメント、会議、スケジュールを操作', type:'CLI + 公式 Skill', latency:'クラウド', desc:'WeCom 公式 CLI（@wecom/cli、MIT）と公式ドメイン Skill に接続：AI が本人としてメッセージとメールの送受信、ドキュメント・スマートシート・スプレッドシート・スマートページの読み書き、ドライブファイル管理、プレゼンテーション作成、会議とスケジュールの作成・照会、ToDo 管理、アドレス帳の照会を行えます。「接続」を押して WeCom アプリで QR コード認証。キー入力は不要です。データは WeCom クラウドを経由します（任意のオンライン機能、opt-in）。', welcomeQueries:['この内容を WeCom スマートドキュメントに変換','WeCom のドキュメントを読む','WeCom スマートシートに子シートを作成','WeCom スマートシートのデータを照会'] },
  dingtalk:{ title:'DingTalk', subtitle:'本人として DingTalk のドキュメント、カレンダー、表、メッセージを操作', type:'CLI + 公式 Skill', latency:'クラウド', desc:'DingTalk 公式 DingTalk Workspace CLI（dws、Apache-2.0）と公式 Skill に接続：AI が本人として DingTalk ドキュメントの読み書き、カレンダーの確認・変更、AI テーブル・オンラインシートの操作、グループメッセージの送受信、ToDo・承認・日誌・メールの処理を行えます。「接続」を押して DingTalk アプリで QR コード認証。キー入力は不要です。', welcomeQueries:['DingTalk ドキュメントを読む','今日の DingTalk スケジュールを確認','DingTalk AI テーブルのデータを照会','DingTalk の ToDo を表示'] },
  card11:{ title:'TAPD アジャイル開発', subtitle:'不具合とイテレーションの自動追跡', desc:'開発管理の中核ツール。AI がプロジェクトのイテレーション進捗を照会し、要件項目を自動分割し、不具合ステータスを更新することで、要件からリリースまでの開発ライフサイクル全体をデジタル化します。' },
  card12:{ title:'CNB クラウドネイティブパイプライン', subtitle:'コードリポジトリと CI/CD オーケストレーション', desc:'クラウドネイティブ開発機能を大規模モデルに提供します。自然言語でコードリポジトリの検索、Issue の作成、PR のレビュー、パイプラインデプロイの実行と監視ができます。' },
  qcc:{ title:'Qichacha（企查查）', subtitle:'企業登記データの認証照会', latency:'クラウド', desc:'企查查エージェントデータプラットフォームの qcc-company リモート MCP に接続します。「接続」を押すと既定で企查查アカウントの OAuth 認証を行います。企查查の API Key をお持ちの場合は任意で入力できます（キーはこの端末のシステム認証情報にのみ保存されます）。', configTitle:'企查查 API Key（任意）', configDescription:'API Key はこの端末のシステム認証情報にのみ保存され、mcp.json には書き込まれません。空のままなら OAuth 認証で接続します。', configFields:[{key:'QCC_API_KEY', label:'企查查 API Key', helpText:'任意。既定は OAuth 認証です。API Key で接続する場合のみ入力してください。', placeholder:'企查查の API Key を貼り付け（任意）'}], welcomeQueries:['ファーウェイの法人情報を照会','Tencent の法人登記情報','BYD の対外投資一覧','アリババの株主構成'] },
  'patsnap-search':{ title:'Patsnap 特許・文献', subtitle:'世界の特許と論文の統合検索。公開番号による詳細取得に対応', latency:'クラウド', desc:'Patsnap リモート MCP に接続し、世界の特許データベースと文献データベースを横断検索できます。自然言語、セマンティック検索、キーワード検索、多次元フィルタリングに対応し、特許公開番号または結果 URL から Markdown 詳細を取得できます。Patsnap API Key の入力が必要です。キーはこの端末のシステム認証情報にのみ保存され、mcp.json には環境変数のプレースホルダーのみ保存されます。', configTitle:'Patsnap API Key を入力', configDescription:'API Key はこの端末のシステム認証情報にのみ保存され、mcp.json に平文で書き込まれません。Patsnap サービスへの接続時に Authorization ヘッダーで送信されます。', configDocLabel:'API Key の取得方法を見る', configFields:[{key:'PATSNAP_API_KEY', label:'Patsnap API Key', helpText:'Patsnap オープンプラットフォーム、または企業管理者が提供する MCP/API 認証情報から取得してください。', placeholder:'Patsnap API Key を貼り付け'}], welcomeQueries:['全固体電池の電解質に関する特許と論文を検索','過去 5 年の CRISPR デリバリーシステムの主要特許と文献を検索','公開番号 CN109123456A の特許詳細を取得','CATL のナトリウムイオン電池の特許ポートフォリオを分析'] },
  'canva-mcp':{ title:'Canva', subtitle:'ポスター、プレゼン、カバー、ブランドテンプレートのデザイン', latency:'クラウド', desc:'Canva リモート MCP に接続します。自然言語でポスター、プレゼンテーション、小紅書（RED）カバー、ブランドテンプレートなどのデザインを生成・編集できます。「接続」を押すとブラウザーが開き、Canva アカウントで認証します。API Key の入力は不要です。デザイン指示、素材、フォルダー、ブランドテンプレートの内容は Canva リモート MCP サービスに送信されます。', welcomeQueries:['新製品発表ポスターを生成','3 ページの製品紹介プレゼンを作成','小紅書のカバーをデザイン','ブランドテンプレートでイベント宣伝画像を生成'] },
  obsidian:{ title:'Obsidian ナレッジベース', subtitle:'ローカルの Obsidian ノートを検索・管理。個人の知識を読み書き', desc:'ローカルの Obsidian ノートの保管庫（vault）を大規模モデルに接続します。全文検索、閲覧、新規作成、編集、名前変更（双方向リンクを自動修正）、削除に対応し、AI があなたの蓄積した知識を活用・維持できます。現在開いている vault を自動認識するため手動設定は不要。ノートもモデルも端末内にあり、知識と計算は端末の外に出ません。', welcomeQueries:['ノートを検索','今日の考えを記録するノートを作成','ナレッジベースにあるドキュメント一覧は？','ノートを要約'] },
  'yuandian-mcp':{ title:'華宇元典リーガルデータ', subtitle:'法律法規、判例文書、企業の司法リスク照会', latency:'クラウド', desc:'華宇元典オープンプラットフォームのリモート MCP に接続します。法律法規、裁判事例、企業の司法リスクなどのリーガルデータを検索できます。「接続」を押すとブラウザーが開き、元典アカウントで認証します。API Key の入力は不要です。', welcomeQueries:['労働契約解除に関する事例を検索','会社の株式責任に関する法規を照会','企業の司法リスクを分析','最近の裁判観点を検索'] },
  pptx:{ title:'PPT 生成', subtitle:'ローカルで編集可能な PowerPoint を直接生成。テーマテンプレート、本物のグラフ、表紙付き', latency:'ローカル', desc:'「PPT / レポートを作って」と言うと、AI がまずアウトラインを提示して確認を取り、内容に合わせてテーマ（9 種類）を選び、編集可能な .pptx を生成します。本物のグラフ、表紙サムネイル付きで、すべてローカル処理。データは端末の外に出ません。初回インストール時に python-pptx 依存関係を自動ダウンロードします（ネットワーク必須）。', welcomeQueries:['Q2 四半期報告 PPT を作成','製品紹介 PPT を作成','プロジェクト提案プレゼンを作成','会社紹介 PPT を作成'] },
  gongwen:{ title:'公文書作成', subtitle:'党政機関の公文書を GB/T 9704 準拠の .docx で直接出力', latency:'ローカル', desc:'「通知を書いて / 意見を起草して」と言うと、AI が文種の構造と定型表現に沿って内容を作成し、レンダラーが党政機関公文書の国家標準フォーマット（方正小標宋のタイトル、仿宋_GB2312 の本文、標準余白、赤いヘッダーと赤い区切り線）を適用して .docx を出力します。すべてローカル処理でデータは端末の外に出ません。「党政機関公文書作成」スキルと併用すると最も効果的です。初回インストール時に python-docx 依存関係を自動ダウンロードします（ネットワーク必須）。', welcomeQueries:['管理弁法の公布に関する通知を起草','ある業務の強化に関する実施意見を作成','会議通知を作成','状況報告を作成'] },
});

// Read-only builtin plugins section (docs/builtin-toolset-contract.md §3.1):
// section title / read-only badge / audit field labels / security level
// descriptions / data-access scope copy. Unknown dataAccess scope keys fall
// back to rendering the raw key on the card and are not listed here.
dictJa.uiBuiltinPlugins = {
  sectionTitle:'内蔵プラグイン',
  kindLabel:'タイプ',
  pageIntro:'アプリに同梱され、アプリと共に更新されるプラグインです。このページは能力とデータアクセス範囲の透明な表示のみを目的としており、アンインストールやオフの操作はできません。',
  readonlyBadge:'内蔵 · 常時有効', readonlyModeBadge:'内蔵 · モード制御',
  toolsLabel:'ツール一覧',
  securityLabel:'セキュリティレベル',
  versionLabel:'バージョン',
  versionNote:'アプリと共に更新',
  dataAccessLabel:'データアクセス範囲',
  levels:{ L0:'読み取り専用：状態を変更せず、内容は信頼できないものとして扱う', L1:'書き込み：ユーザーに見える副作用を伴う（メッセージ送信、タスク作成など）', L2:'破壊的：削除・上書きなど不可逆な操作。明示的な認可が必要' },
  dataAccess:{ 'sessions.read':'この端末のセッションストレージ（読み取り専用）', 'sessions.write':'この端末の他セッションへのメッセージ送信・作成（書き込み）', 'automations.read':'本機の定期タスク一覧（読み取り専用）', 'automations.write':'本機の定期タスクの作成・変更・削除（書き込み）' },
};

// Shared copy for builtin-feature degradation (docs/builtin-toolset-contract.md
// §3.3 hook): reused by future per-feature settings pages for the "feature
// disabled" degradation of existing entry points.

dictJa.uiBuiltinFeatures = { disabledNotice:'この内蔵機能はオフになっています。関連する入口と機能は無効です。' };

Object.assign(dictJa.uiCodexWorkspace, { showRawErrors:false, operationFailed:'ワークスペースの操作に失敗しました。再試行してください' });

dictJa.uiComponents = { openNavigation:'ナビゲーションを開く' };

dictJa.uiToolRender = {
  running: '実行中', done: '完了', failed: '失敗',
  other: 'その他', toolUnknown: '(不明)',
};

dictJa.uiChatView = {
  placeholderSceneAdjust:'選択した要素をどのように調整したいかを記述してください',
  placeholderSceneDataViz:'データを貼り付けるか指標を記述して、可視化ダッシュボードを生成',
  placeholderScenePoster:'生成・調整したいビジュアルポスターを記述してください',
  placeholderScenePpt:'生成したい PPT のテーマや修正内容を記述してください',
  placeholderPersonalWorkbench:'テンプレートを選んでプロンプトを編集',
  placeholderWorkDocument:'公文のテーマ、文種、送受信先と重要な要件を記述してください',
  agentName:'品悟',
  designEditGroup:'編集',
  designElementFallback:'要素',
  designAdjustSelected:(label, raw)=>`現在選択中の ${label} を調整：${raw}`,
};

dictJa.uiMainApp = { petSummon:'コンパニオンを呼び出す', closeNavigation:'ナビゲーションを閉じる', superPermFailed:'高度な実行権限を有効にできません', searchSaveFailed:'検索設定の保存に失敗しました。もう一度お試しください', petSessionMissing:'対象のセッションが存在しません', petTaskStartFailed:'タスクを開始できませんでした', detachedSessionMissing:'対象の Coding セッションが存在しないか、削除されました', detachedSessionLoadFailed:'Coding セッションの読み込みに失敗しました。ウィンドウを閉じて再試行してください', panelLoadFailed:err=>`パネルの読み込みに失敗しました: ${err}`, viewLoadFailed:'ページの読み込みに失敗しました。ネットワークを確認して再試行してください', viewReload:'再読み込み' };

dictJa.uiToolCommon = {
  open: '開く', coverAlt: 'カバー',
  pinAriaLabel: 'スマートチェック', wuAriaLabel: '詳細チェック',
  diffCollapse: '折りたたむ', diffExpand: 'diff をすべて展開', diffCollapseAria: 'diff を折りたたむ',
  today: '今日', tomorrow: '明日', dayAfterTomorrow: '明後日', dayN: n => `${n}日目`,
  weatherFallback: '天気', currentCity: '現在の都市',
  forecastToday: '今日の予報', forecastTomorrow: '明日の予報',
  humidity: '湿度', wind: '風向', windLevel: w => `${w}級`,
  tempHigh: '最高', tempLow: '最低',
  stockOpen: '始値', stockHigh: '高値', stockLow: '安値',
  builtinEnabled: '内蔵 · モード制御', comingSoon: '近日公開',
  disconnect: '切断', uninstall: 'アンインストール', reauthorize: '再認証',
  connect: '接続', configure: '設定', install: 'インストール', update: '更新',
  repair: '修復', editDisplay: '編集',
};

dictJa.uiChatScenes = {
  documentWriting: {
label: '公文書作成',
preparing: '公文書作成機能を準備しています...',
ready: '公文書作成を有効にしました。生成を開始します',
failure: '公文書作成機能の準備に失敗しました。しばらくしてからもう一度お試しください。',
  },
  dataVisualization: {
label: 'データ可視化',
preparing: 'データ可視化機能を準備しています...',
ready: 'データ可視化を有効にしました。生成を開始します',
failure: 'データ可視化機能の準備に失敗しました。しばらくしてからもう一度お試しください。',
  },
  pptDesign: {
label: 'PPT デザイン',
preparing: 'PPT 生成機能を準備しています...',
ready: 'PPT 生成を有効にしました。生成を開始します',
failure: 'PPT 生成機能の準備に失敗しました。しばらくしてからもう一度お試しください。',
  },
  missingCapabilities: (ids) => `不足している機能：${ids}`, switchedOffPacks: (ids) => `次のツールは現在オフになっています。入力欄のツールリストでオンにしてから再試行してください：${ids}`, notAppliedPacks: (ids) => `次のパックはまだ有効になっていません（インストール中の可能性があります）。しばらくしてから再試行してください：${ids}`,
  attachmentPrompt: '添付内容に基づいて処理を続けてください。',
  // 個人ワークベンチ テンプレートチップの表示名。personal-workbench-scene.js の
  // title（中国語原文）は下書き一致とメッセージ meta で使うため正本のまま、
  // 描画時にテンプレート id でこちらのローカライズ名を解決する。
  workbenchTemplates: {
    'life-log': '生活ログ',
    'personal-ledger': '家計簿',
    'study-plan': '学習プラン',
    'task-board': 'タスクボード',
    'job-tracker': '就活管理',
    'travel-planner': '旅行プラン',
    'fitness-checkin': '運動チェックイン',
  },
};

Object.assign(dictJa.uiScheduled, {
  createFromChat: 'AI チャットで作成',
  chooseHour: '時を選択',
  chooseMinute: '分を選択',
  daySeparator: '、',
});

dictJa.uiKnowledge = {
  downloadOutput: '成果物をダウンロード',
  filePathLabel: 'ファイルパス：',
};

Object.assign(dictJa.uiConversation, {
  retryReply: '再生成',
  forkTurn: 'このターンから分岐', forkTurnTip: 'このターンを終点として、会話内容を損なわない新規セッション分岐を作成します', forkFailed: 'セッションの分岐に失敗しました', forkSwitchFailed: '分岐は保存されましたが、切り替えに失敗しました', unknownError: '不明なエラー',
  callingTool: name => `${name} を呼び出し中`,
  copyCode: 'コードをコピー',
  inputPlaceholder: '入力してください',
  otherAnswer: 'その他',
  otherPlaceholder: 'その他',
});

Object.assign(dictJa.uiPet, {
  activityThinking: '思考中…',
  activityProcessing: '処理中…',
  activityUsingTool: n => `${n} を使用中`,
  activityCallingTool: 'ツールを呼び出し中…',
  activityContinuing: '処理を続行中…',
  activityInputNeeded: '入力が必要です',
  activityTaskFailed: 'タスクで問題が発生しました',
  activityTaskDone: 'タスクが完了しました',
  activityStartFailed: 'タスクを開始できませんでした',
  activityTitleFallback: '現在のタスク',
  loadFailedRetry: (a, b) => `${a}、${b}`,
});

dictJa.uiPlatformMisc = {
  htmlLang: 'ja',
  appTitle: 'PINVOU アシスタント',
  petTitle: 'PINVOU デスクトップコンパニオン',
  hostFilePicker: {
pickFolderTitle: 'デスクトップのフォルダーを選択', pickFileTitle: 'デスクトップのファイルを選択',
close: '閉じる', goUp: '上の階層へ', loadingPath: 'デスクトップのフォルダーを読み込み中…', loading: '読み込み中…',
cancel: 'キャンセル', chooseThisFolder: 'このフォルダーを選択', choose: '選択',
currentFolder: path => `現在のフォルダー：${path}`, selectedCount: n => `${n} 件選択中`,
thisComputer: 'この PC', home: 'ホーム', emptyFolder: 'このフォルダーに選択できる項目はありません',
loadFailed: err => `読み込みに失敗しました：${err}`, workspaceNotAuthorized: '先にデスクトップでローカルフォルダーへの遠隔アクセスを許可してください', alreadyOpen: 'ファイル選択ダイアログはすでに開いています',
listingFailed: 'デスクトップのファイル一覧の読み込みに失敗しました。もう一度お試しください。',
listingTruncated: 'フォルダーが大きすぎるため、一部の項目のみ表示しています',
  },
  webClientErrors: {
stateNotReady: '遠隔操作の状態が未準備のため、デスクトップのイベントを処理できません',
unnegotiatedEvent: event => `デスクトップが未ネゴシエーションの遠隔操作イベントを送信しました：${event}`,
rpcFailed: 'リモート呼び出しに失敗しました',
incompatibleDesktop: 'デスクトップのバージョンが現在の遠隔操作に対応していません。先にデスクトップを更新してください',
unsupportedCommand: command => `現在のデスクトップはこの遠隔操作コマンドに未対応です：${command}`,
commandNotAllowed: command => `遠隔操作では ${command} の呼び出しは許可されていません`,
invalidRequestId: 'リモート呼び出しのリクエスト ID が無効です',
requestInFlight: 'リモート呼び出しのリクエストが進行中です',
invokeTimeout: command => `リモート呼び出しがタイムアウトしました：${command}`,
  },
};

dictJa.uiSettingsView = {
  memoryDeleteConfirm: '削除するとこのメモリは今後使用されません。削除しますか？',
  memoryTimeSaved: '保存済み',
  memoryTimeToday: '本日更新',
  memoryTimeDaysAgo: n => `${n} 日前に更新`,
  memoryTimeDate: (month, day) => `${month}月${day}日に更新`,
  memoryOrganize: 'AI でメモリを整理',
  memoryOrganizeDesc: '重複を統合し、古い項目を削除して、長期メモリを簡潔で正確に保ちます',
  memoryOrganizing: '整理中',
  memoryOrganizeNoChange: 'メモリはすでに整っています。今回の変更はありません',
  memoryOrganizeSummary: (merged, updated, deleted) => `統合 ${merged} 件、更新 ${updated} 件、削除 ${deleted} 件`,
  memoryOrganizeFailed: reason => `メモリの整理に失敗：${reason}`,
  memoryLastOrganized: time => `前回の整理：${time}`,
  visualDesignSkillName: 'ビジュアルデザイン',
  serviceFeishu: 'Feishu（Lark）',
  serviceWecom: 'WeCom',
  serviceDingtalk: 'DingTalk',
  serviceTmeet: 'Tencent Meeting',
  detectFailed: '検出に失敗しました',
  modelLabel: 'モデル',
  codingPlanModelIdPlaceholder: '例：glm-5',
  searchProviderBing: 'Bing',
  searchProviderMetaso: 'Metaso',
  searchProviderBocha: 'Bocha',
  searchProviderBaidu: 'Baidu',
  searchProviderTavily: 'Tavily',
};

dictJa.uiArtifacts = {
  zoomFit:'ウィンドウに合わせる', zoomActual:'実際のサイズ', zoomCustom:'カスタム', zoomOut:'キャンバスを縮小', zoomIn:'キャンバスを拡大',
  switchArtifact:'成果物を切り替え', currentMtime:time=>`現在の更新日時 ${time}`,
  closePreviewAria:'成果物プレビューを閉じる', closePreviewTitle:'プレビューを閉じる',
  fsExitEdit:'編集モードを終了して右側のプレビューに戻る', fsEnterEdit:'編集モードに入る：プレビューを拡大して選択要素を編集',
  fsExitFullBack:'全画面を終了して右側のプレビューに戻る', fsEnterPreview:'成果物プレビューを全画面表示', fsExit:'全画面を終了', fsEnter:'全画面表示',
  fsExitEditShort:'編集を終了', fsEditMode:'編集モード',
  aiRefreshed:'成果物を更新しました', aiCanContinue:'説明を続けられます', aiCallingTool:name=>`ツール ${name} を呼び出し中`,
  aiThinking:'思考中', aiWaitingModel:'モデルの応答を待っています', aiSent:'送信済み、処理待ち',
  aiUpdated:'更新済み', aiNoUpdate:'更新なし', aiStopped:'停止しました', aiAdjusting:suffix=>`調整中${suffix}`,
  aiPhElement:'選択した要素をどう調整するか説明してください', aiPhDesign:'このデザインをどう調整するか説明してください',
  send:'送信', previewRefreshed:'プレビューを更新しました', canContinue:'説明を続ける', stop:'停止',
  diTypes:{ element:'要素', graphic:'図形', button:'ボタン', link:'リンク', input:'入力コントロール', text:'テキスト', card:'カード', container:'コンテナ' },
  diNoSelection:'未選択', diSelected:type=>`${type}を選択中`,
  diFontSystem:'システムデフォルト', diFontCustom:'カスタムフォント', diFont:'フォント',
  diFontYaHei:'Microsoft YaHei', diFontPingFang:'PingFang SC', diFontSimSun:'SimSun', diFontSimHei:'SimHei', diFontKaiTi:'KaiTi', diFontFangSong:'FangSong', diFontSourceHanSans:'Source Han Sans SC', diFontSourceHanSerif:'Source Han Serif SC',
  diPickColor:color=>`色 ${color} を選択`, diClear:'クリア', diDone:'完了',
  diChangeFallback:'デザイン変更', diSelectHint:'プレビュー内の要素を選択してください', diCollapseDetails:'詳細を閉じる', diViewDetails:'詳細を表示',
  diChangeGroupEdit:'編集', diChangeGroupTextEdit:'テキスト編集', diChangeGroupResize:'サイズ変更', diChangeGroupMove:'移動', diChangeTypeText:'テキスト',
  diClearChanges:'変更をクリア', diNoLocation:'位置情報なし',
  diSecCommon:'よく使う編集', diText:'テキスト', diFontSize:'文字サイズ', diFontWeight:'文字の太さ', diAlign:'配置',
  diOptDefault:'デフォルト', diAlignLeft:'左揃え', diOptCenter:'中央', diAlignRight:'右揃え', diAlignJustify:'両端揃え', diTextColor:'文字色',
  diSecAppearance:'外観', diBgColor:'背景色', diBorderColor:'枠線の色', diRadius:'角丸', diOpacity:'不透明度', diBgImage:'背景画像',
  diSecSize:'サイズ', diWidth:'幅', diHeight:'高さ',
  diSecAdvanced:'高度なスタイル', diCollapse:'折りたたむ', diExpand:'展開',
  diLineHeight:'行の高さ', diLetterSpacing:'文字間隔', diBgSize:'背景サイズ', diBgSizePlaceholder:'cover / contain', diBgPosition:'背景位置',
  diRepeat:'繰り返し', diRepeatNone:'繰り返さない', diRepeatX:'横方向に繰り返す', diRepeatY:'縦方向に繰り返す',
  diMinWidth:'最小幅', diMaxWidth:'最大幅', diMinHeight:'最小高さ', diMaxHeight:'最大高さ',
  diMarginTop:'上マージン', diMarginRight:'右マージン', diMarginBottom:'下マージン', diMarginLeft:'左マージン',
  diPaddingTop:'上パディング', diPaddingRight:'右パディング', diPaddingBottom:'下パディング', diPaddingLeft:'左パディング',
  diGap:'間隔', diRowGap:'行間隔', diColumnGap:'列間隔',
  diDisplay:'表示', diDisplayBlock:'ブロック', diDisplayFlex:'フレックス', diDisplayGrid:'グリッド', diDisplayInline:'インライン', diDisplayInlineBlock:'インラインブロック', diOptHidden:'非表示',
  diDirection:'方向', diDirRow:'横方向', diDirRowReverse:'横方向（反転）', diDirColumn:'縦方向', diDirColumnReverse:'縦方向（反転）',
  diJustify:'主軸', diOptStart:'先頭', diOptEnd:'末尾', diJustifyBetween:'両端に配置', diJustifyAround:'均等に配置',
  diAlignItems:'交差軸', diStretch:'引き伸ばす',
  diOverflow:'オーバーフロー', diOptVisible:'表示', diOverflowClip:'クリップ', diOverflowScroll:'スクロール', diOptAuto:'自動',
  diPosition:'配置方法', diPosRelative:'相対', diPosAbsolute:'絶対', diPosFixed:'固定', diPosSticky:'追従',
  diTop:'上', diRight:'右', diBottom:'下', diLeft:'左', diZIndex:'重なり順',
  diVisibility:'可視性', diVisCollapse:'折りたたみ', diCursor:'カーソル',
  diChangesLog:n=>`デザイン変更 ${n} 件`, diEmpty:'空',
};

dictJa.uiSessionMention = { menuTitle:'セッションを参照', menuEmpty:'一致するセッションがありません', dropHint:'ドロップしてこのセッションを参照', chipRemove:name=>`参照 ${name} を削除`, cardJump:label=>`セッションを開く: ${label}`, cardUnavailable:'セッションは削除されました', cardDisabled:'機能オフ', disabledNotice:'セッション参照機能がオフのため、参照はメッセージとともに送信されません' };
dictJa.uiSessionMessage = { from:name=>`セッションから：${name}`, fromUnknown:'別のセッションから', jump:name=>`セッションを開く：${name}`, unavailable:'セッションが削除されました' };

// app-automations scheduled-task tool card (tool-renderers.jsx create card).
dictJa.uiScheduledTaskTool = { listLabel:'一覧', duplicateNote:'再リクエスト：上記はこのリクエストキーに対応する結果です。', created:'定期タスクを作成しました', updated:'定期タスクを更新しました', deleted:'定期タスクを削除しました', deletedNote:'実行履歴はアーカイブされ、タスクはスケジュールされません。', pending:'リクエストを送信しました。アプリが結果を確認できていません。定期タスクパネルで確認できます', promptLabel:'プロンプト', limitSuffix:n=>` · 上限${n}件`, nameQuote:n=>`「${n}」`, mismatchNote:'この冪等キーは別のペイロードで処理済みです。今回送信したフィールドは適用されていません。',updatedName:'名称変更' };

Object.assign(dictJa.uiAttachments, { uploading:pct=>`アップロード中 ${pct}%`,  deviceUploadEmpty:name=>`${name} は空のため添付できません`, deviceUploadUnavailable:'現在、このデバイスから添付ファイルをアップロードできません', deviceUploadInvalid:name=>`${name} は有効な添付ファイルではありません`, deviceUploadFailed:name=>`${name} をアップロードできませんでした。もう一度お試しください。`, deviceUploadDigestInvalid:'添付ファイルの整合性ダイジェストが無効です。もう一度お試しください', deviceUploadIntegrityMismatch:'添付ファイルの内容が転送中に破損しました。再度アップロードしてください', deviceUploadCacheFull:'アップロードバッファがいっぱいです：別の大きな添付ファイルをアップロード中です。完了してから再試行してください', deviceParsedTooLarge:'解析後の添付ファイルがリモートデスクトップのキャッシュ上限 32 MB を超えているため追加できません', deviceCacheFull:'リモートデスクトップの添付キャッシュがいっぱいです。1つ削除してから再試行してください' });

Object.assign(dictJa.uiToolStore, {
  toolNames:{ feishu:'Feishu', wecom:'WeCom', dingtalk:'DingTalk', tmeet:'Tencent Meeting' },
  connectTitle:name=>`${name} に接続`,
  wecomScanHint:'WeCom アプリでスキャンしてください', wecomQrAlt:'WeCom ログイン用QRコード', waitingAuth:'認証を待機中…', openInBrowser:'ブラウザーで開く',
  connected:'接続済み', installed:'インストール済み', keyRequired:'キーが必要', localLatency:'ローカル',
  cancel:'キャンセル', ok:'了解', newChat:'新しいチャット',
  installHint:'ツールスイッチはデフォルトでオフです。新しいツールは入力欄のツールリストでオンにしてから利用してください', removeHint:'削除しました。新しい会話ではこのツールは読み込まれません', firstUseOnlineInstall:'初回接続時に公式 CLI をダウンロードして検証します',
  configTitle:name=>`「${name}」の設定`, configConnect:'接続', configDocDefault:'設定ガイドを見る',
  obsidianGuide:{
not_installed:{ title:'Obsidian のインストールが必要です', body:'「Obsidian ナレッジベース」は Obsidian と併用します。まだインストールされていません。インストールして保管庫を作成すると接続できます。', primary:'Obsidian をダウンロード', retry:'インストールしました。再検出' },
no_vault:{ title:'保管庫がまだありません', body:'Obsidian は検出されましたが、保管庫がまだ作成されていません。Obsidian で保管庫を作成してから接続してください。', primary:null, retry:'作成しました。再検出' },
vault_missing:{ title:'保管庫フォルダーが見つかりません', body:'以前の保管庫フォルダーが見つかりません。Obsidian で開き直すか、新しい保管庫を作成してから接続してください。', primary:null, retry:'再検出' },
desktopHint:'先にデスクトップで Obsidian をインストールして保管庫を作成し、ここで再検出してください。',
  },
  connectedTool:name=>`${name} に接続しました`, disconnectedTool:name=>`${name} から切断しました`,
  connectedQuoted:name=>`「${name}」に接続しました`, installedQuoted:name=>`「${name}」をインストールしました`, uninstalledQuoted:name=>`「${name}」をアンインストールしました`,
  validatedToolsDiscovered:tools=>`検証済み — 検出されたツール: ${tools.join('、')}`,
  connectedBanner:name=>`${name} に接続済み · ツールスイッチはデフォルトでオンです。入力欄のツールリストで管理できます`,
  connectedBannerIma:'Tencent ima に接続済み · ツールスイッチはデフォルトでオフです。入力欄のツールリストでオンにできます',
  uploadedSkill:'ユーザーがアップロードしたスキル',
  oauthBrowserTimeout:'ブラウザーからの認証コールバックを受信できませんでした。認証が完了したか確認するか、後で再度お試しください。',
  stoppingAuth:'ブラウザー認証の待機を停止しています…', authWaitCancelled:'ブラウザー認証の待機をキャンセルしました。後で再度認証できます。', cancelFailed:'キャンセルに失敗しました。再試行できます。認証の待機は継続中です。',
  oauthConfigError:'OAuth 設定エラー', oauthNoServerName:name=>`「${name}」は MCP server name を宣言していないため、認証を開始できません。`,
  connectingTool:name=>`「${name}」に接続中`, installingTool:name=>`「${name}」をインストール中`,
  writingMcpConfig:'MCP 設定を書き込んでいます…', validatingApiKey:'API キーとリモートツールを確認しています…', downloadingDeps:'初回インストールでは依存関係をダウンロードします。しばらくお待ちください…',
  waitingBrowserAuth:'ブラウザーでの認証完了を待機しています。', browserOpenedWaiting:'ブラウザーを開きました。認証を待機しています…',
  operationFailedWith:e=>`操作に失敗しました：${e}`,
  importingSkill:'プラグインパッケージをインポート中…', validatingSkillPackage:'検証・展開中', importFailedWith:e=>`インポートに失敗しました：${e}`,
  editDisplayTitle:name=>`「${name}」の表示情報を編集`, displayNameLabel:'表示名', displayNamePlaceholder:'空の場合はデフォルト名に戻ります',
  displayDescriptionLabel:'表示説明', displayDescriptionPlaceholder:'空の場合はデフォルトの説明に戻ります',
  editDisplayHint:'表示のみを変更し、パッケージ ID と内容は変更されません。単一スキルのパッケージでは説明を SKILL.md に同期します（空にすると元の値に戻します）。',
  editDisplaySave:'保存', editDisplaySaved:'表示設定を保存しました',
  uploadSkillPackage:'プラグインパッケージをアップロード', dropSkillZipHere:'ドロップでプラグインパッケージ (zip) またはスキルファイル (.md) をインポート', zipTooLarge:mb=>`ファイルが ${mb}MiB の上限を超えています`, visibilityLoadFailed:'表示設定の読み込みに失敗しました。再試行してください（保存済みの設定は変更されません）。',
  updatedQuoted:name=>`「${name}」を更新しました`, updateSkillTitle:name=>`「${name}」を更新`,
  updateSkillOverwriteHint:'ストアの最新バージョンで上書きします。このスキルへのローカルの変更は失われます。',
  notConnectedYet:name=>`「${name}」はまだ接続されていません。`,
  openBrowserFailed:'ブラウザーを開けませんでした。もう一度お試しください',
  mini:{ scan:'スキャン待ち', install:pct=>`インストール ${pct}%`, extract:pct=>`展開 ${pct}%`, connecting:'接続中', title:'タップして進捗を表示' },
  feishuSteps:[
{ key:'runtime', label:'ランタイムを準備', sub:'アプリ同梱の Node を使用' },
{ key:'cli', label:'接続コンポーネントをインストール', sub:'lark-cli · 初回は約 40 秒' },
{ key:'connect', label:'接続して認証', sub:'アプリ ID を作成' },
{ key:'qr', label:'スキャンしてログイン', sub:'Feishu アプリでスキャン' },
  ],
  wecomSteps:[
{ key:'runtime', label:'ランタイムを準備', sub:'アプリ同梱の Node を使用' },
{ key:'cli', label:'接続コンポーネントをインストール', sub:'wecom-cli · 初回は約 40 秒' },
{ key:'qr', label:'スキャンしてログイン', sub:'WeCom アプリでスキャン' },
  ],
  dingtalkSteps:[
{ key:'runtime', label:'ランタイムを準備', sub:'アプリ同梱の Node を使用' },
{ key:'cli', label:'接続コンポーネントをインストール', sub:'dws · 初回は約 40 秒' },
{ key:'qr', label:'スキャンしてログイン', sub:'DingTalk アプリでスキャン' },
  ],
  // Connector flow-card failures, keyed by the error code the backend attaches (or the failed step's fallback code).
  connectorErrors:{
    runtime_prepare_failed:'コネクターの実行環境を準備できませんでした。再試行してください。',
    cli_install_failed:'コネクターをインストールできませんでした。ネットワークを確認して再試行してください。',
    auth_start_failed:'ログインを開始できませんでした。再試行してください。',
    registration_failed:'アプリの登録が完了していません。再接続してください。',
    auth_failed:'ログイン認証が完了していません。再接続してください。',
    consent_persist_failed:'接続は完了しましたが、デフォルトOFFの同意状態の保存に失敗しました。入力欄のツールリストでコネクタをオフにしてから、再接続してください。',
    connect_consent_persist_failed:'認証は完了しましたが、コネクタの有効状態の保存に失敗しました。外部には何も公開されていません。再接続して再試行してください。',
    connect_consent_commit_incomplete:'認証は完了しましたが、コネクタの有効状態の確定に失敗しました。現在も有効ですが、並行して実行中の操作によって取り消される可能性があります。確定するには再接続してください。',
    skills_enable_failed:'認証は完了しましたが、スキルを有効化できませんでした。再試行してください。',
    cli_data_access_disabled:'組織のDingTalk CLIデータアクセスが有効になっていません。組織の管理者に、DingTalkオープンプラットフォームの開発者設定で「Allow members to access their personal data via CLI」を有効にするよう依頼し、再度サインインしてください。',
    unknown:'接続に失敗しました。後で再試行してください。',
  },
  emptyNoMatch:'一致するツールが見つかりません', emptyNoInstalled:'インストール済みのツールはまだありません', emptyNoTools:'ツールが見つかりません',
  emptyNoMatchHint:'別のキーワードを試すか、綴りを確認してください。', emptyNoInstalledHint:'ストアでコネクターやスキルをインストールすると、ここに表示されます。', emptyNoInstalledHintReadonly:'デスクトップにツールやスキルはまだインストールされていません。',
  emptyNoToolsHint:'検索語を変更するか、API 開発ドキュメントをご確認ください。',
  detailInterfaceType:'インターフェース種別', detailOfficialSupport:'公式サポート', detailVersion:'現在のバージョン', detailStableRelease:'安定版リリース', detailLatency:'平均レイテンシー', detailGlobalAccel:'グローバルアクセラレーション',
  aboutTitle:'この機能について',
  oauthOutcome:{
connectedTitle:name=>`「${name}」に接続しました`, timeoutTitle:name=>`${name} の認証がタイムアウトしました`, cancelledTitle:name=>`${name} の認証がキャンセルされました`,
serviceErrorTitle:name=>`${name} の認証サービスエラー`, failedTitle:name=>`${name} の認証に失敗しました`,
tokenMissing:'認証フローは成功を返しましたが、ローカルで OAuth token が検出されませんでした。このツールは有効になりません。再度認証してください。', incomplete:'認証が完了していません。再接続してください。',
  },
});

Object.assign(dictJa.uiChatView, { memStatusRemembered:'記憶しました', memStatusArchived:'アーカイブしました', memStatusDeleted:'削除しました', memStatusArchivedNotice:'メモリをアーカイブしました', memStatusDeletedNotice:'メモリを削除しました' });

Object.assign(dictJa.uiToolStore, { storeData: {
  skills: {
'government-writing': { title:'党政機関の公文作成', subtitle:'通知・意見などの法定文種。定型表現・階層番号・セルフチェック付き', desc:'規範的な党政機関の公文（通知、意見…）を作成：文種別の構造テンプレート、定型表現ライブラリ、階層番号体系、帳票照合のセルフチェックを内蔵し、構造化された公文内容を生成します。プラグインセンターの「公文作成」プラグインと併用すれば、GB/T 9704 準拠の .docx を直接出力できます。', latency:'ローカル' },
pptx: { title:'PPT 生成', subtitle:'編集可能な PowerPoint をローカルで直接生成。テーマテンプレート・本物のグラフ・表紙付き', desc:'編集可能な PowerPoint をローカルで直接生成：テーマテンプレート・本物のグラフ・表紙付き。テーマを入力するだけで構造化されたプレゼン資料をすばやく作成できます。', latency:'ローカル' },
visualizer: { title:'データ分析の可視化', subtitle:'Chart.js ダッシュボード / グラフ分析 / HTML 可視化', desc:'構造化データ・表の集計・ビジネス指標を、Pinvou のホスト体験に合った HTML 可視化ダッシュボードに変換します。デフォルトで Chart.js、アクセシブルな canvas、カスタム凡例、フラット配色を使用し、.html 成果物カードとして提供します。', latency:'ローカル' },
'package-author': { title:'プラグインパッケージ標準化', subtitle:'スキル/MCP/関数をアップロード可能な標準プラグインに整理', desc:'散在するスキル（SKILL.md）、MCP サービス、またはそれらの組み合わせを、Pinvou ストアがインポートできる標準プラグインに整理します：plugin.json、mcp/manifest.json、SKILL.md の frontmatter を補い、アイコンを生成し、命名とレイアウトを検証して、ディレクトリまたは zip を出力します。', latency:'ローカル' },
'skill-author': { title:'スキル作成', subtitle:'一言の説明から、きちんとした SKILL.md スキルを生成', desc:'ユーザーの一言の説明を、使えるスキル（SKILL.md ディレクトリ）に変えます：name / description / 本文の指示を生成し、命名と構造を検証します。アップロード可能なパッケージとして納品したい場合は、続けて「プラグインパッケージ標準化」のルールで plugin.json とアイコンを補い、標準パッケージを書き出して、最後にユーザーへインストールするか尋ねます。', latency:'ローカル' },
'tencent-docs-skill': { title:'Tencent ドキュメント', subtitle:'オンラインドキュメント / 表計算 / スライド / スマートシートの作成・編集・管理', desc:'Tencent Docs 公式 MCP スキル（v1.0.41 適合版）：プラグインセンターの「Tencent Docs MCP」コネクターと併用します。公式のカテゴリルーティング（スマートドキュメント / Word / Excel / PPT / マインドマップ / フローチャート / スマートシート）と完全なツール API リファレンスを内蔵。Token はコネクターがこの端末のシステム認証情報に書き込みます。', latency:'クラウド' },
'visual-design': { title:'ビジュアルデザイン', subtitle:'デザインシステム級の Web ページ / バナー / ポスター / レジュメを直接生成', desc:'内蔵の自動スキル：モデルが必要に応じて自動で読み込み、デザインシステム級の美観で Web ページ / バナー / ポスター / レジュメなどを直接生成します。インストール不要でいつでも利用できます。', version:'内蔵', latency:'ローカル' },
  },
  categories: { all:'すべて', collab:'連携・コラボ', docs:'ドキュメント・ナレッジ', dev:'開発', finance:'金融データ', life:'生活・実用', other:'その他' },
} });

Object.assign(dictJa.uiToolStore, {
  groupByType:'タイプ別', groupByBusiness:'業務別',
  typeGroups:{ bundle:'プラグインパッケージ', mcp:'MCP', skill:'スキル', cli:'CLI 連携', api:'API & Webhook', upcoming:'近日公開' },
  // Singular per-item badges (store cards, recycle rows); typeGroups stays plural for chips and section headers.
  typeLabels:{ bundle:'プラグインパッケージ', mcp:'MCP', skill:'スキル', cli:'CLI 連携', api:'API & Webhook' },
  // Preset-catalogue interface-type descriptors (the static cards in tool-common.jsx), keyed by the exact data literal.
  catalogTypes:{ 'MCP Server':'MCP', 'Remote MCP':'リモート MCP', 'REST API':'REST API', 'OpenAPI Skill':'OpenAPI スキル', 'Webhook/API':'Webhook/API', 'Action Skill':'アクションスキル', 'Skill':'スキル' },
  recycleBin:'ごみ箱', recycleBinTitle:'プラグインのごみ箱', recycleBinEmpty:'ごみ箱は空です', recycleBinEmptyHint:'アップロードしたプラグインをアンインストールするとここに移動します。復元または完全に削除できます。',
  recycleBinLoadFailed:'ごみ箱の読み込みに失敗しました。もう一度お試しください。', recycleBinLoading:'ごみ箱を読み込み中…', recycledAt:time=>`移動日時: ${time}`,
  recycleRestore:'復元', recycleRestoreUnavailable:'パッケージファイルが見つからないため復元できません', recyclePurge:'完全に削除',
  recyclePurgeTitle:name=>`「${name}」を完全に削除しますか？`, recyclePurgeHint:'この操作は取り消せません。プラグインパッケージのファイルは完全に削除されます。',
  recycleRestored:name=>`「${name}」を復元しました`, recycleRestoredCredentials:name=>`「${name}」を復元しました。認証情報はアンインストール時に削除されているため、再度入力してください。`, recyclePurged:name=>`「${name}」を完全に削除しました`,
  recycleExport:'エクスポート', recycleExportUnavailable:'パッケージファイルが見つからないためエクスポートできません', recycleExported:name=>`${name} としてエクスポートしました`,
  movedToRecycleBinQuoted:name=>`「${name}」をアンインストールし、ごみ箱に移動しました`,
  uninstallBusy:'タスクや未処理の作業が終了したことを確認できないため、アップロードしたプラグインをアンインストールできません。タスクを完了または一時停止してから再試行してください。',
  uninstallReleaseFailed:'プラグインの実行リソースが安全に解放されたことを確認できないため、アンインストールを中止しました。しばらくしてから再試行してください。失敗が続く場合は、アプリを終了し、プラグインのプロセスが終了したことを確認してください。',
});

Object.assign(dictJa, {
  remoteKbAddContent:'追加', remoteKbUploadFolder:'フォルダ追加',
  remoteKbDocumentTrashConfirm:'「{name}」をゴミ箱へ移動しますか？', remoteKbDocumentTrashHint:'「ゴミ箱を表示」から復元できます。', remoteKbDocumentTrashed:'ゴミ箱へ移動しました', remoteKbDocumentRestored:'文書を復元しました',
  remoteKbUploadExisting:'登録済み', remoteKbUploadExistingIndexing:'登録済み・処理中', remoteKbUploadExistingStillIndexing:'登録済み・処理継続中', remoteKbUploadExistingFailed:'登録済み・処理失敗',
  remoteKbUploadSuccess:'アップロード: {count}', remoteKbUploadExistingSummary:'登録済み: {count}', remoteKbUploadProcessingSummary:'処理中: {count}', remoteKbUploadFailedSummary:'失敗: {count}',
  remoteKbFolderSummary:'{count} 件の文書を検出', remoteKbFolderSkipped:'{count} 件をスキップ', remoteKbFolderEmpty:'インポート可能な文書がありません', remoteKbFolderLimitExceeded:'1 回のフォルダインポートは 10,000 件までです',
});

// 通常チャットの下書き状態で使う作業ディレクトリ選択 UI
// （features/chat/ComposerWorkspaceSelector.jsx）。code モードの
// uiCodex 下書きセレクターと文言を揃える。
dictJa.uiChatWorkspace = {
        pickFailed:'ディレクトリ選択に失敗しました',
  defaultWorkspace:'既定のワークスペース', defaultWorkspaceDesc:'Pinvou が管理するセッション用ディレクトリを使用します',
  chooseDirectory:'ディレクトリを選択…', chooseDirectoryDesc:'そのディレクトリで Agent を直接作業させます',
  recentDirectories:'最近使用した項目', unknownDirectory:'不明なディレクトリ',
  // 作業ディレクトリに紐付けたセッションで初めて YOLO に切り替える際の
  // 一度きりの確認カード（uiCodex の modeYoloConfirm* と同じ意味だが、
  // 「プロジェクトディレクトリ」ではなく「作業ディレクトリ」の表現のため別キー）。
  yoloConfirmTitle:'YOLO モードに切り替えますか？', yoloConfirmBody:'このモードでは、モデルが作業ディレクトリを全自動で読み書きし、shell コマンドを実行できます。段階的な承認はありません。',
  yoloConfirmHint:'確認後はグローバルに記憶され、今後は表示されません。',
  yoloConfirmHintWeb:'Web 版ではこの確認を保存できないため、YOLO に入るたびに再度表示されます。', yoloConfirmOk:'確認', yoloConfirmCancel:'キャンセル',
};

// セッションの「その他」メニューにあるワークスペース表示ダイアログ
// （features/projects/SessionWorkspaceDialog.jsx）：セッションがアクセスできる
// フォルダーのスナップショット（§6 キーチェーン、roots[0] = 作成時の cwd の
// メインフォルダー）を読み取り専用で表示します。未バインドのセッション
// （既定のワークスペース / コードの一時セッション）には実際の範囲をでっち上げず、
// 正直な注記だけを表示します。
dictJa.uiSessionWorkspace = {
  title:'ワークスペースを表示', scope:'アクセス可能なフォルダー', primary:'主',
  unknownFolder:'不明なフォルダー',
  unbound:'フォルダー未バインド：Pinvou が管理する既定のセッション用ディレクトリを使用しています',
};

dictJa.uiSettingsDetail.memoryLoadFailed = 'メモリプロフィールの読み込みに失敗しました。再試行してください。';


dictJa.uiSettingsDetail.memoryDeleteFailed = 'メモリの削除に失敗しました。再試行してください。';
dictJa.uiSettingsDetail.memorySaveFailed = 'メモリプロフィールの保存に失敗しました。再試行してください。';
Object.assign(dictJa.uiSettingsDetail, MEMORY_REFUSAL_COPY.ja);

dictJa.uiSettingsDetail.memorySourceUnavailable = '一部のメモリ情報を一時的に利用できません。前回正常に読み込んだ内容を保持しています。';

dictJa.uiSettingsDetail.memoryRuntimeRefreshFailed = 'メモリは保存されましたが、現在のセッションのメモリコンテキストを更新できませんでした。';

dictJa.uiSettingsDetail.memorySnapshotRefreshFailed = 'メモリ情報は読み込まれましたが、概要スナップショットを更新できませんでした。';

dictJa.uiSettingsDetail.memoryTopicCleanupRequired = 'メモリは更新されました。以前のトピック情報は使用中でなくなった後に自動的に整理されます。';

Object.assign(dictJa.uiSettingsDetail, {
  reasoningEffort:'思考の深さ', reasoningEffortTiers:{ off:'オフ', low:'低', medium:'中', high:'高', max:'最大' },
  reasoningProbePending:'サーバータイプを検出中…', reasoningProbeUnsupported:'このエンドポイントは思考の深さの調整をサポートしていません',
  reasoningThinkingAlwaysOn:'このモデルは常に思考を行い、オフにできません',
  saving:'保存中', localDetectionTargets:'vLLM、Ollama、LM Studio などのローカルサービスを検出',
  redetect:'再検出', detect:'検出', noRunningLocalModel:'実行中のローカルモデルが見つかりません', localPortLabel:'ポート', localPortPlaceholder:'例: 8080', localPortInvalid:'ポートが無効です：1〜65535 の数値を入力してください', modelNotLoadedTag:'未読み込み', modelNotLoadedHint:'メモリ未読み込み。初回使用時に自動でロードされます',
  add:'追加', manualLocalModel:'ローカルモデルを手動追加',
  manualLocalModelDesc:'API URL とモデル ID を入力', cloudModels:'クラウドモデル',
  localModels:'ローカルモデル', toolCalling:'ツール呼び出し', apiKeyRequired:'API Key が必要',
  noAuthToggleLabel:'API Key 不要', noAuthHint:'セルフホストのゲートウェイや認証不要のサービス向け：リクエストに Authorization ヘッダーを送らず、チャットにも API Key は不要です。',
  testBeforeSave:'保存前にサービスが利用可能かテストできます', modelContextWindowPlaceholder:'例: 1048576', modelContextWindowHint:'空欄ならシステム既定（未収録モデルは 128K の保守値）。新しいモデルは公式のコンテキスト長を入力してください（例: 1M なら 1048576）。',
  addProvider:provider=>`${provider} を追加`, editProvider:provider=>`${provider} を編集`,
  autoDetectLocalModel:'ローカルモデルを自動検出',
  codingPlanTestUnavailable:'現在このプロバイダーの接続テストはできませんが、設定は保存できます',
  connectionMessages:{ ok:'接続に成功しました', auth_invalid:'API Key が無効です。確認して再入力してください', auth_forbidden:'この API Key にはアクセス権がありません', billing:'アカウント残高が不足しています。チャージするか、別のモデルに切り替えてください', rate_limited:'リクエストが多すぎるか、割り当てが不足しています。後でもう一度お試しください', redirect:'サービスアドレスがリダイレクトされ、可用性を確認できませんでした', request_invalid:'リクエスト形式が受け付けられませんでした。モデル設定を確認してください', timeout:'接続がタイムアウトしました。ネットワークまたはローカルサービスの起動を確認してください', tls_error:'セキュリティ証明書の検証に失敗しました。プロキシまたはネットワーク環境を確認してください', dns_failed:'サービスアドレスを解決できませんでした。ネットワークを確認してください', connection_refused:'サービスに接続できませんでした。ローカルのモデルサービスが起動しているか確認してください', server_unavailable:'サービスが一時的に利用できません。後でもう一度お試しください', endpoint_not_found:'エンドポイントを利用できません', method_not_allowed:'エンドポイントはテストリクエストに対応していません', http_error:'接続に失敗しました。設定を確認して再試行してください', unknown:'接続に失敗しました。後でもう一度お試しください' },
  catalogSections:{ coding_plan:'Coding Plan', official_api:'公式 API', aggregator:'集約プラットフォーム', custom:'カスタム互換エンドポイント' },
  providerCatalog:{
    local:{title:'ローカルモデル',desc:'ローカルサービスのデフォルトモデル'}, glm_coding_plan:{title:'Zhipu Coding Plan / GLM Coding Plan',configTitle:'Zhipu Coding Plan',desc:'コーディングと Agent 向けの専用エンドポイント'},
    tencent_coding_plan:{title:'Tencent Cloud Coding Plan',configTitle:'Tencent Cloud Coding Plan',desc:'Tencent Cloud のコーディングプラン用エンドポイント'},
    tencent_token_plan:{title:'Tencent Cloud Token Plan',configTitle:'Tencent Cloud Token Plan',desc:'Tencent Cloud TokenHub Token Plan サブスクリプション専用ゲートウェイ'},
    kimi_coding_plan:{title:'Kimi Coding Plan',configTitle:'Kimi Coding Plan',desc:'Kimi のコーディング向け専用エンドポイント'},
    deepseek:{title:'DeepSeek',configTitle:'DeepSeek',desc:'DeepSeek 公式 API'}, kimi:{title:'Kimi China',configTitle:'Kimi',desc:'Moonshot 公式 API'},
    glm:{title:'Zhipu Open Platform / GLM API',configTitle:'GLM API',desc:'Zhipu Open Platform の標準 API'},
    minimax:{title:'MiniMax China',configTitle:'MiniMax',desc:'MiniMax 公式 API'}, mimo:{title:'MiMo',desc:'Xiaomi MiMo 公式 API'},
    qwen:{title:'Qwen',desc:'Alibaba Cloud DashScope 互換 API'}, doubao:{title:'Doubao',desc:'Volcengine Ark 公式 API'},
    glm_coding_plan_global:{title:'Zhipu Coding Plan Global / GLM Coding Plan Global',configTitle:'Zhipu Coding Plan Global',desc:'z.ai のコーディング・Agent 向け専用エンドポイント'},
    kimi_global:{title:'Kimi Global',configTitle:'Kimi Global',desc:'Moonshot 国際版 API'},
    glm_global:{title:'Zhipu GLM API (z.ai)',configTitle:'GLM API (z.ai)',desc:'Zhipu 国際版 z.ai API'},
    minimax_global:{title:'MiniMax Global',configTitle:'MiniMax Global',desc:'MiniMax 国際版 API（キーは国内版と共通ではありません）'},
    qwen_token_plan:{title:'Qwen Token Plan',configTitle:'Qwen Token Plan',desc:'Alibaba Token Plan サブスクリプション専用ゲートウェイ'},
    qwen_global:{title:'Qwen International',configTitle:'Qwen International',desc:'Alibaba Cloud Model Studio 国際版 API'},
    openai:{title:'OpenAI',configTitle:'OpenAI',desc:'OpenAI 公式 API'},
    anthropic:{title:'Anthropic Claude',configTitle:'Anthropic Claude',desc:'Anthropic 公式 API（Messages ネイティブプロトコル）'},
    gemini:{title:'Google Gemini',configTitle:'Google Gemini',desc:'Gemini API（OpenAI 互換エンドポイント）'},
    xai:{title:'xAI Grok',configTitle:'xAI Grok',desc:'xAI 公式 API'},
    volcengine_coding_plan:{title:'Volcengine Ark Coding Plan',configTitle:'Volcengine Ark Coding Plan',desc:'Volcengine Ark のコーディングプラン用エンドポイント'},
    qwen_coding_plan:{title:'Qwen Coding Plan',configTitle:'Qwen Coding Plan',desc:'Alibaba Cloud Model Studio のコーディングプラン専用エンドポイント'},
    openrouter:{title:'OpenRouter',configTitle:'OpenRouter',desc:'OpenRouter アグリゲーター公式 API'},
    siliconflow:{title:'SiliconFlow China',configTitle:'SiliconFlow',desc:'SiliconFlow 中国公式 API'},
    siliconflow_global:{title:'SiliconFlow Global',configTitle:'SiliconFlow Global',desc:'SiliconFlow 国際 API（キーは地域別）'},
    mistral:{title:'Mistral AI',configTitle:'Mistral AI',desc:'Mistral 公式 API（欧州のフラッグシップベンダー）'},
    meta:{title:'Meta Model API (Muse Spark)',configTitle:'Meta Model API',desc:'Meta 公式モデル API'},
    together:{title:'Together AI',configTitle:'Together AI',desc:'Together AI オープンモデルホスティング'},
    groq:{title:'Groq',configTitle:'Groq',desc:'Groq 超低レイテンシ推論プラットフォーム'},
    openai_compatible:{title:'OpenAI Compatible',desc:'カスタム OpenAI 互換エンドポイント'},
    openai_responses:{title:'OpenAI Responses Compatible',desc:'カスタム OpenAI Responses 互換エンドポイント'},
  },
  imageCapability:'画像入力', imageCapabilityEnabled:'画像対応', imageCapabilityDisabled:'画像非対応', imageCapabilityPinvou:'自動処理',
  visionModel:'ビジョンモデル', visionModelNone:'なし', visionModelDesc:'現在のモデルが画像を扱えない場合、このモデルで画像を解析します',
  imagePrivacyDesc:'クラウドモデルを使用する場合、画像は選択したモデルプロバイダーに送信されます。ローカルモデルの画像はこの端末から出ません。',
  imageCapabilityTest:'画像テスト', imageCapabilityTestHint:'単色のテスト画像を送信して、モデルが画像を認識できるか確認します。実際にモデルを呼び出すため、料金が発生する場合があります',
  imageCapabilityTestSupported:'画像対応', imageCapabilityTestUnsupported:'画像認識に対応していません',
  imageCapabilityTestUnverified:'画像を正しく認識できませんでした。原因は不明です',
  imageCapabilityTestError:'テストに失敗しました。接続と API Key を先に確認してください',
  imageCapabilityTestReply:summary=>`モデルの回答：${summary}`,
  imageCapabilityTestEnableHint:'上の画像入力を「画像対応」に設定できます',
  imageCapabilityTestResponseTimeout:'テスト応答の読み込みがタイムアウトしました。ネットワークを確認して再試行してください',
  imageCapabilityTestResponseInterrupted:'テスト応答が途中で中断されました。ネットワークを確認して再試行してください',
  imageCapabilityTestResponseTooLarge:'テスト応答が大きすぎるため確認できませんでした',
  imageCapabilitySaveFailed:error=>`保存に失敗しました：${error}`,
  // 保存を拒否した理由を機械可読に分類したキー（[refusal:<code>] トークン）。
  // SettingsRefusal と as_str のワイヤ表記は
  // src-tauri/src/platform/prefs/mod.rs を参照（モデル保存コマンドは
  // src-tauri/src/app/commands/settings.rs）。キー名は契約であり、変更時は
  // Rust 側の SettingsRefusal::as_str も同時に変更すること。
  modelSaveRefusals:{
    settings_read_degraded:'設定ファイルを読み取れないか解析できないため、この保存は拒否され、設定は変更されていません。settings.json を修復または削除してから再試行してください。',
    settings_read_quarantined:'設定ファイルを解析できなかったため、この保存は拒否され、保存操作自体は何も書き込んでいません。元のファイル内容は設定ファイルの隣にバックアップとして保持されています。エディターまたはポップオーバーを閉じて、モデル一覧の最新の保存済みモデルを確認してください：一覧に存在しなくなったレコードは元のレコードのまま編集できませんが、同じ情報で新しいモデルとして追加し直すことはできます（必要に応じてバックアップコピーの値を参照してください）。古いレコードがまだ表示される場合、またはレコードが一覧から消えて再追加できない場合は、アプリを再起動してモデル一覧を再読み込みしてください。読み込みが成功すれば、モデルを再度追加できます。',
    duplicate_identity:'同じモデル ID とサービスアドレスのモデルが既に存在します。そのレコードを編集するか、別のモデル ID またはサービスアドレスを選択してください。',
    credential_read_failed:'認証情報ストアから保存済みの認証情報を読み取れないため、保存を拒否しました。保存済みの設定は変更されていません。',
    keyring_unreachable:'システムキーチェーンを利用できないため、認証情報を確認または書き込めませんでした。保存を拒否し、保存済みの設定は変更されていません。',
    credential_store_unavailable:'認証情報ストアを利用できないため、認証情報を安全に保存できず、保存を拒否しました。既存の設定は変更されていません。ストアのロック解除または修復（またはファイルバックエンドへの切り替え）をしてください。ファイルバックエンドを選択済みの場合は、その保存パスが存在し書き込み可能か確認して修復してください。その後、再試行してください。',
    credential_write_failed:'認証情報をストレージへ書き込めませんでした（ディスク容量不足、権限不足、認証情報ストアの破損・過大、またはキーチェーンの形式・サイズエラーの可能性があります）。保存を拒否し、保存済みの設定は変更されていません。ディスクの空き容量とストレージの書き込み権限を確認してから再試行してください。',
    settings_write_failed:'設定ファイルの書き込みに失敗しました（ロックファイルの作成・オープン・ロック取得の失敗、ディスク容量不足、または権限不足の可能性があります）。保存は拒否され、保存済みの設定は変更されていません。空き容量と、settings.json およびロックファイルの権限を確認してから再試行してください。',
    settings_recovery_required:'設定ファイルを安全に置き換えできませんでした：settings.json 本体が現在存在せず、今回の書き込みはコミットまで完了していません。書き込み中断のリカバリコピー（書き込もうとした新しい内容と／または以前の内容のバックアップ、.settings.json.tmp-… や .settings.json.bak-… の形式のファイル名）が隣に残っている場合があり、以前の設定が変更されていないことは保証されません。今すぐ再試行すると、settings.json が既定値から再作成され、以前の設定はそれらのコピーの中にしか残らないおそれがあります。再試行は控えて、まず最新の .settings.json.bak-… コピーを settings.json として復元し（またはコピーを確認して必要な内容を保管してから）、保存を再試行してください。',
    record_removed_during_edit:'編集中のモデルが削除されました（例：別のウィンドウやプロセスによって）。この保存は拒否され、何も書き込んでいません。モデル一覧は可能な範囲で再読み込み済みです：エディターまたはポップオーバーを閉じて一覧を確認し、必要なレコードをそこで編集するか、同じ情報で新しいモデルとして追加し直してください。削除されたレコードがまだ表示される場合、または一覧の読み込みに失敗してモデルを再追加できない場合は、アプリを再起動してモデル一覧を再読み込みしてください。読み込みが成功すれば、モデルを再度追加できます。',
    converted_stock_identity_occupied:'正規化後、デフォルトモデルの識別子は別のモデルに使用されています。別のサービスアドレスまたはモデル ID を選択してください。',
    destination_identity_occupied:'正規化後の対象の識別子は別のモデルに使用されています。別のサービスアドレスまたはモデル ID を選択してください。',
    credential_recovery_failed:'保存は拒否されましたが、以前に保存した認証情報の復元にも失敗したため、保存済みの設定と認証情報ストアが一致していない可能性があります。ログを確認し、認証情報を修復または再入力してから再試行してください。',
  },
  visionModelProbing:'画像テスト中…',
  visionModelProbeError:summary=>`このモデルは画像認識テストに合格せず、ビジョンモデルとして使用できません。モデル設定を確認して再試行してください${summary ? `：${summary}` : ''}`,
});

Object.assign(dictJa.uiAttachments, {
  imageUnsupported:'現在のモデルは画像に対応していません。画像対応モデルに切り替えるか、モデル設定でビジョンモデルを構成してください。',
  imageUnknown:'現在のモデルの画像入力能力は不明です。画像に対応している場合は、モデル設定で画像入力能力を「画像対応」に設定してください。ビジョンモデルを構成することもできます。',
  imageCloudUpload:'画像はメッセージとともに、選択したモデルプロバイダーに送信されます。',
  imageCloudUploadVision:'画像は、構成したビジョンモデルのプロバイダーに分析のため送信されます。',
});

Object.assign(dictJa.uiSettingsDetail.modelDescriptions, {

  'Coding Plan 自动模型':'Coding Plan 自動モデル',
  '自动模型，智能路由':'自動モデル（スマートルーティング）',
  'Hy 套餐专属模型':'Hy プラン専用モデル',
  '极速多模态，200 tokens/s':'高速マルチモーダル、200 tokens/s',
  '快速高性价比，夜间同样四折（个人版）':'高速で高コストパフォーマンス、夜間も通常の 40%（個人版）',
  '官方将于 2026-11-18 下线':'2026-11-18 に提供終了予定',
  '高速款，官方将于 2026-11-18 下线':'高速モデル、2026-11-18 に提供終了予定',
  '官方已转 Legacy，2026-11-18 下线':'公式レガシー化済み。2026-11-18 に提供終了',
  '官方已转 Legacy，高速款 2026-11-18 下线':'公式レガシー化済み。高速モデルは 2026-11-18 に提供終了',
  'K3 长上下文模型':'K3 長コンテキストモデル',
  'K3 256K 上下文，价格更低':'K3 256K コンテキスト、より低価格',
  '上代 Opus，兼容保留':'前世代の Opus。互換性のため保持',
  '最新旗舰':'最新フラッグシップ', '上代旗舰推理':'前世代フラッグシップ推論',
  '均衡性价比':'バランス型で高コストパフォーマンス', '快速高性价比':'高速で高コストパフォーマンス',
  '旗舰推理与编码':'フラッグシップ推論とコーディング', '均衡智能与成本':'知能とコストのバランス',
  '低成本高并发':'低コスト・高スループット', '上代旗舰':'前世代フラッグシップ',
  '快速经济':'高速で経済的',
  '最新 Flash，均衡高性价比':'最新 Flash、バランス型で高コストパフォーマンス',
  '上代旗舰推理（预览）':'前世代フラッグシップ推論（プレビュー）',
  '最新旗舰，复杂编码与推理':'最新フラッグシップ、複雑なコーディングと推論',
  // Model catalog entries (src/features/settings/model-catalog.js items[].desc)
  '旗舰编码模型，全套餐支持':'フラッグシップコーディングモデル、全プラン対応', '原生多模态编码模型，额度三倍':'ネイティブマルチモーダルコーディングモデル、利用枠3倍',
  '历史模型，请求自动切换至 GLM-5.3':'レガシーモデル、リクエストは GLM-5.3 に自動切替', '历史模型，自动切换至 GLM-5.3-Flash':'レガシーモデル、GLM-5.3-Flash に自動切替',
  '历史模型，请求自动路由至 GLM-5.3':'レガシーモデル、リクエストは GLM-5.3 に自動ルーティング', '历史模型，自动路由至 GLM-5.3-Flash':'レガシーモデル、GLM-5.3-Flash に自動ルーティング',
  'V4.1-Flash 原厂直供':'V4.1-Flash（公式提供）',
  '官方更多模型档':'公式「その他のモデル」枠',
  'MiMo 全模态轻量款':'MiMo フルモーダル軽量モデル',
  '多模态高性价比':'マルチモーダルで高コストパフォーマンス', '最新多模态高性价比':'最新マルチモーダル、高コストパフォーマンス',
  'Kimi 最新旗舰':'Kimi 最新フラッグシップ', 'Kimi 编码模型':'Kimi コーディングモデル', 'MiniMax 最新旗舰':'MiniMax 最新フラッグシップ',
  'V4.1-Flash 主力，1M 上下文，支持图片输入':'V4.1-Flash の主力モデル。1M コンテキスト、画像入力対応', '在售；官方确认 2026-09-14 后继续提供且计费不变':'販売中。公式に 2026-09-14 以降も提供継続・課金は変更なし',
  '最新旗舰，强制思考':'最新フラッグシップ、思考は常時オン', '旗舰模型，1M 上下文多模态':'フラッグシップモデル、1M コンテキスト・マルチモーダル',
  '最新旗舰，1M 上下文':'最新フラッグシップ、1M コンテキスト',
  'Hy4 预览':'Hy4 プレビュー',
  'Hy4 套餐模型':'Hy4 プランモデル',
  '上代旗舰推理（纯文本）':'前世代フラッグシップ推論（テキストのみ）', '上代快速款':'前世代の高速モデル',
  '正式旗舰，夜间 22:00-08:00 四折（个人版）':'正式フラッグシップ、22:00-08:00 は通常の 40%（個人版）',
  '轻量兼容款，支持图像输入':'軽量互換モデル、画像入力対応',
  '最新推荐，统一模型 ID 自动升级':'最新の推奨モデル、統一モデル ID で自動更新', '低成本低时延，效果比肩 2-1-pro':'低コスト・低レイテンシ、2-1-pro に匹敵',
  '编程特化（预览），官方即将下线':'コーディング特化（プレビュー）。公式によりまもなく提供終了予定', '稳定通用，官方即将下线':'安定した汎用モデル。公式によりまもなく提供終了予定', '最强旗舰':'最強フラッグシップ',
  '近 Astra 旗舰，编码与 Agent（默认）':'Astra に匹敵するフラッグシップ、コーディングと Agent（デフォルト）',
  '上代均衡旗舰':'前世代のバランス型フラッグシップ',
  '低价高效':'低価格かつ高速',
  'GPT-5.6 家族旗舰，推理与编码':'GPT-5.6 ファミリーのフラッグシップ、推論とコーディング',
  '最强旗舰，高难推理与长程 Agent':'最強フラッグシップ、高難度推論と長時間エージェント',
  '上代旗舰，兼容保留':'前世代フラッグシップ、互換性のため保持', '新一代 Opus，对标 Fable 5.1，较 Opus 5 降本 40%':'新世代 Opus、Fable 5.1 相当、Opus 5 より 40% 低コスト',
  '新均衡款，较 Sonnet 5 快 30%+，至多省 30%':'新バランスモデル、Sonnet 5 より 30%+ 高速、最大 30% 低価格',
  '上代均衡款，兼容保留':'前世代のバランスモデル、互換性のため保持',
  '最新小旗舰，100K 以下请求较 4.5 降价 90%':'最新の小型フラッグシップ、100K 以下のリクエストで 4.5 より 90% 低価格',
  '上代快档，200K 上下文，Azure 端 2026-11-15 下线':'前世代の高速モデル、200K コンテキスト。Azure では 2026-11-15 に提供終了予定',
  '已弃用，请求自动路由至 3.6-flash':'非推奨。リクエストは 3.6-flash へ自動ルーティング',
  // 2026-11-03 refresh: K3.1 Pro / K2 サンセット / GA リネーム / 新ベンダーグループ。
  '最新旗舰，原生视觉，1M 上下文':'最新フラッグシップ、ネイティブビジョン、1M コンテキスト',
  '最新旗舰高速款':'最新フラッグシップの高速モデル',
  '上代旗舰（当前默认），1M 上下文':'前世代フラッグシップ（現行デフォルト）、1M コンテキスト',
  '代码场景；K2 系列已停新用户，官方拟 2026 年 12 月底下线':'コーディング向け。K2 シリーズは新規登録受付終了、2026年12月末の提供終了を公式が予定',
  '高速代码场景；K2 系列拟 2026 年 12 月底下线':'高速コーディング向け。K2 シリーズは 2026年12月末の提供終了を公式が予定',
  '稳定可用；K2 系列拟 2026 年 12 月底下线':'安定版。K2 シリーズは 2026年12月末の提供終了を公式が予定',
  'K2.8 Preview，最高 1M':'K2.8 Preview、最大 1M',
  'K2.7 Code 高速款，256K':'K2.7 Code 高速モデル、256K',
  'Kimi 编码模型（官方推荐档）':'Kimi コーディングモデル（公式推奨枠）',
  'GA 新旗舰（2026-10-19），高效多模态':'GA フラッグシップ（2026-10-19）、高効率マルチモーダル',
  '通用能力，官方将于 2026-11-17 下线':'汎用。2026-11-17 に提供終了',
  '经济款，生成略慢':'エコノミーティア、生成はやや遅い',
  '快速响应（1017 快照）':'高速応答（1017 スナップショット）',
  '快速响应，原厂升级 1017 快照':'高速応答、同一 ID のまま 1017 スナップショットに更新',
  '高能力模型（Pro 档）':'高性能モデル（Pro ティア）',
  '上代旗舰（Pro 档）':'前世代フラッグシップ（Pro ティア）',
  '6.1 高效款，视觉推理与计算机操作':'GPT-6.1 高効率ティア、視覚推論とコンピュータ操作',
  '6.1 高效款':'GPT-6.1 高効率ティア',
  '6.1 均衡旗舰':'GPT-6.1 バランス型フラッグシップ',
  '已弃用，自动路由至 3.8-flash；Vertex 端 2027-01-28 下线':'非推奨。3.8-flash へ自動ルーティング。Vertex では 2027-01-28 に提供終了',
  '上代稳定 Flash；Vertex 端 2026-11-19 下线':'前世代の安定 Flash。Vertex では 2026-11-19 に提供終了',
  '编码特化模型':'コーディング特化モデル',
  '轻量款，支持图像理解':'軽量ティア、画像理解対応',
  '当前默认，1M 上下文多模态':'現行デフォルト、1M コンテキスト・マルチモーダル',
  '上一代，仍在服务':'前世代、現在も提供中',
  'MiniMax GA 新旗舰':'MiniMax GA フラッグシップ',
  'MiniMax 上代旗舰':'MiniMax 前世代フラッグシップ',
  'Claude 新一代 Opus（注意点号拼写）':'Claude 新世代 Opus（ドット表記に注意）',
  'Gemini 最新旗舰':'最新 Gemini フラッグシップ',
  '腾讯 Hy4 预览':'Tencent Hy4 プレビュー',
  'StepFun 预览旗舰':'StepFun プレビューフラッグシップ',
  '通义旗舰托管版':'Qwen フラッグシップのホスティング版',
  '多模态中坚款，已弃用':'マルチモーダルの中核モデル、非推奨',
  '旗舰推理，已弃用':'フラッグシップ推論、非推奨',
  'Kimi 上代旗舰':'Kimi 前世代フラッグシップ',
  'Kimi K3.1 旗舰（套餐页 1M 名单）':'Kimi K3.1 フラッグシップ（プランの 1M コンテキスト対応リスト掲載）',
  'Kimi 旗舰，1M 上下文':'Kimi フラッグシップ、1M コンテキスト',
  'GLM 旗舰':'GLM フラッグシップ',
  'GLM 高速款':'GLM 高速モデル',
  '通义 1M 托管版':'Qwen ホスティング版、1M コンテキスト',
  '高能力模型，1M 上下文':'高性能モデル、1M コンテキスト',
  '高速款，1M 上下文':'高速モデル、1M コンテキスト',
  '最强旗舰，Agent 与计算机操作':'Agent とコンピュータ操作のための最強フラッグシップ',
  '上一代版本':'前世代バージョン',
  '开放权重推理模型':'オープンウェイト推論モデル',
  '开放权重轻量推理':'オープンウェイト軽量推論',
  'Llama 旗舰档（企业套餐）':'Llama フラッグシップティア（エンタープライズプラン）',
  '极速轻量档（企业套餐）':'超高速軽量ティア（エンタープライズプラン）',
  '旗舰，编码与 Agent 默认推荐':'フラッグシップ、コーディングと Agent のデフォルト推奨', '上代旗舰，编码与 Agent':'前世代フラッグシップ、コーディングと Agent',
  '4.20 推理，1M 上下文':'4.20 推論、1M コンテキスト', '4.20 非推理，1M 上下文':'4.20 非推論、1M コンテキスト',
  '快速可靠，强工具调用':'高速で安定、ツール呼び出しに強い', '代码 Agent，256K 上下文':'コーディングエージェント、256K コンテキスト',
  '全模态，低成本':'フルモーダル、低コスト', '旗舰效果，极速输出':'フラッグシップ品質、超高速出力',
});

dictJa.uiSettingsDetail.customCodingPlanDesc = 'Coding Plan モデル ID を手動入力';
dictJa.uiSettingsDetail.customTokenPlanDesc = 'Token Plan モデル ID を手動入力';
dictJa.uiSettingsDetail.modelAlias = '別名';
dictJa.uiSettingsDetail.modelAliasPlaceholder = '任意（例：日常アシスタント）';

dictJa.uiSettingsDetail.customModelTitles = {
  glm:'カスタム GLM モデル', qwen:'カスタム Qwen モデル',
  openai_compatible:'カスタム互換モデル', openai_responses:'カスタム Responses モデル', glm_coding_plan:'カスタム GLM Coding Plan モデル',
  tencent_coding_plan:'カスタム Tencent Cloud Coding Plan モデル', tencent_token_plan:'カスタム Tencent Cloud Token Plan モデル', kimi_coding_plan:'カスタム Kimi Coding Plan モデル',
  volcengine_coding_plan:'カスタム Volcengine Ark Coding Plan モデル', qwen_coding_plan:'カスタム Qwen Coding Plan モデル',
  openrouter:'カスタム OpenRouter モデル', siliconflow:'カスタム SiliconFlow モデル', siliconflow_global:'カスタム SiliconFlow モデル',
  mistral:'カスタム Mistral モデル', meta:'カスタム Meta モデル', together:'カスタム Together モデル', groq:'カスタム Groq モデル',
};

// features/chat バックグラウンドタスク表示の辞書項目（uiChat は既存のためマージ）
Object.assign(dictJa.uiChat, {
  bgTasks: 'バックグラウンドタスク',
  bgTasksRunning: n => `${n} 件のバックグラウンドタスク実行中`,
});
// restored: baseline catalog descriptions (referenced by the model catalog data)
Object.assign(dictJa.uiSettingsDetail.modelDescriptions, { '本地服务默认模型': 'ローカルサービスのデフォルトモデル'
});
// restored: inline catalog descriptions from jaBase (referenced by the model catalog)
Object.assign(dictJa.uiSettingsDetail.modelDescriptions, { '高能力模型': '高性能モデル', '快速响应': '高速応答', '代码场景': 'コーディング向け', '高性价比': 'コストパフォーマンス重視', '通用能力': '汎用', '兼容保留': '互換性オプション', '轻量模型': '軽量モデル'
});

// エンドポイントモデル自動検出(仕様 §2.6/§2.9):「モデル一覧を取得」ボタンと
// 候補パネル、最大出力フィールド、テスト接続時の自動入力通知。ACP 側のキーは
// uiAcpProviders クラスタに追加。
Object.assign(dictJa.uiSettingsDetail, {
  fetchModelList:'モデル一覧を取得', fetchingModelList:'モデル一覧を取得中…',
  modelListTitle:'エンドポイントのモデル一覧', modelListClose:'閉じる', modelListFilterPlaceholder:'モデル ID を絞り込み…',
  addModelRow:'追加', addAllModels:'すべて追加',
  addAllConfirm:n=>`${n} 件のモデルを追加します。同じモデル ID とサービスアドレスで保存済みのものは自動的にスキップされます。続行しますか？`,
  addAllTruncated:n=>`件数が多いため、先頭の ${n} 件のみ追加します。`,
  addedCount:n=>`${n} 件のモデルを追加しました`,
  saveModelUnknownError:'モデルの保存に失敗しました。もう一度お試しください',
  addedCountPartial:(n,error)=>`${n} 件のモデルを追加しました。一部のモデルは追加されませんでした：${error}`,
  addedCountPartialHeld:(n,held,error)=>`${n} 件のモデルを追加しました。バッチを停止したため ${held} 行は追加を試みていません：${error}`,
  addedCountReloadFailed:(n,error)=>`${n} 件のモデルを追加しました。保存後の一覧更新に失敗しました：${error}。モデルリストの再試行から保存済みリストを再読み込みしてください。`,
  modelsListRefreshDegraded:'更新後の一覧を読み取れず、保存済みリストが一時的に利用できません（保存済みエントリ自体は保持されています）',
  savedListReadFailed:'保存済みモデルリストを読み取れませんでした。保存済みエントリ自体は保持されています。再試行してリストを再読み込みできます。',
  retrySavedListLoad:'再試行',
  retryingSavedListLoad:'再試行中…',
  noModelsFound:'エンドポイントはモデルを返しませんでした',
  authRequiredHint:'エンドポイントは有効な認証情報を要求しています（401/403）。API Key を入力して再試行してください',
  unsupportedHint:'このエンドポイントはモデル一覧に対応していません',
  modelMaxOutput:'最大出力', modelMaxOutputPlaceholder:'例: 32768',
  modelMaxOutputHint:'空欄ならコンテキストの段階に応じて自動で宣言されます。プロセスの予算を超える場合は小さい値が採用されます。',
  factSourceEndpoint:'エンドポイント', factSourceCatalog:'カタログ',
  filledFromEndpoint:'エンドポイントの検出結果から入力しました',
  modelAlreadySaved:'保存済み',
  modelDuplicateExists:'同じモデル ID とサービスアドレスのモデルが既に存在します。再度保存する必要はありません',
  modelDuplicateExistsEdit:'同じモデル ID とサービスアドレスの別のエントリが既に存在します。重複を削除するか、このエントリを変更してから保存してください',
  fetchUnavailable:'このバージョンではまだモデル一覧を取得できません',
  modelListFilterEmpty:'フィルターに一致するモデルはありません',
  modelListTruncated:'エンドポイントの応答またはコンテキスト取得が途中で打ち切られたため、結果は不完全な場合があります',
  modelListMoreCount:n=>`他 ${n} 件があります — フィルターで絞り込んでください`,
  modelListMoreCountPlain:n=>`他 ${n} 件があります`,
});
Object.assign(dictJa.uiAcpProviders, {
  fetchModels:'モデル一覧を取得', fetchingModels:'モデル一覧を取得中…',
  fetchUnavailable:'このバージョンではまだモデル一覧を取得できません',
});

Object.assign(dictJa.uiChat, {
  modelRecoveryWaiting: 'モデルサービスのレート制限です（{attempt}/{max} 回）。次の試行：{time}。「停止」で待機を取り消せます。',
  modelRecoveryChildWaiting: 'モデルサービスのレート制限です（{attempt}/{max} 回）。次の試行：{time}。回復を待機しています。',
  modelRecoveryInterrupted: 'レート制限からの自動復旧は終了しました（{attempt}/{max} 回試行）。通知された再試行時刻は {time} です。',
  modelRecoveryUnknownTime: '不明',
});

Object.assign(dictJa.uiChat, { modelRecoveryAgent: 'サブタスク {agent}：' });

Object.assign(dictJa.uiChat, { modelRecoveryChildStopped: 'レート制限の待機が終了しました。', modelRecoveryCancelled: 'レート制限の待機を取り消しました。', modelRecoveryStopped: 'レート制限の待機が終了しました。このターンの結果を確認してください。' });
