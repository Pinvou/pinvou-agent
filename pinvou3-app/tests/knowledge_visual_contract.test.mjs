import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

const knowledgeSource = await readFile(new URL('../src/features/knowledge/KnowledgeView.jsx', import.meta.url), 'utf8');
const remoteKnowledgeSource = await readFile(new URL('../src/features/remote-knowledge/RemoteKnowledgeView.jsx', import.meta.url), 'utf8');
const composerControlsSource = await readFile(new URL('../src/features/chat/composer-controls.jsx', import.meta.url), 'utf8');

test('shared knowledge dialogs portal their full-viewport overlay to document.body', () => {
  assert.match(remoteKnowledgeSource, /import \{ createPortal \} from 'react-dom';/);
  assert.match(
    remoteKnowledgeSource,
    /return typeof document === 'undefined' \? dialog : createPortal\(dialog, document\.body\);/,
  );
  assert.match(remoteKnowledgeSource, /className="fixed inset-0 z-\[80\]/);
  assert.match(remoteKnowledgeSource, /role="dialog"[\s\S]*?aria-modal="true"/);
  assert.match(remoteKnowledgeSource, /onMouseDown=\{event => event\.stopPropagation\(\)\}/);
});

test('BGE download uses an accessible numeric circular progress indicator', () => {
  const indicator = knowledgeSource.slice(
    knowledgeSource.indexOf('function ModelProgressIndicator'),
    knowledgeSource.indexOf('const KnowledgeView'),
  );
  assert.match(indicator, /role="progressbar"/);
  assert.match(indicator, /aria-valuenow=\{percent\}/);
  assert.match(indicator, /strokeDasharray=\{MODEL_PROGRESS_CIRCUMFERENCE\}/);
  assert.match(indicator, /strokeDashoffset=\{progressOffset\}/);
  assert.match(indicator, /\{percent\}<span[\s\S]*?>%<\/span>/);
  assert.doesNotMatch(indicator, /style=\{\{ width:/);
});

test('BGE model loading keeps a distinct indeterminate status', () => {
  const indicator = knowledgeSource.slice(
    knowledgeSource.indexOf('function ModelProgressIndicator'),
    knowledgeSource.indexOf('const KnowledgeView'),
  );
  assert.match(indicator, /if \(!downloading\)/);
  assert.match(indicator, /role="status" aria-live="polite"/);
  assert.match(indicator, /animate-spin motion-reduce:animate-none/);
  assert.match(knowledgeSource, /<ModelProgressIndicator[\s\S]*?downloading=\{downloading\}[\s\S]*?percent=\{dlPct\}/);
});

test('the remote owner-model download entry is capability-gated, fail closed', () => {
  // loongarch64 的服务端下载漏斗（begin_model_download）必然拒绝；共享知识库宿主面板的
  // 下载按钮必须与 KnowledgeView 的模型卡同向门控：prop 为 true 才渲染，快照未到达或
  // 渲染点漏传时隐藏，而不是渲染一个必然失败的按钮。
  assert.match(remoteKnowledgeSource, /function RemoteKnowledgeView\(\{ t, localEmbedSupported \}\)/);
  assert.match(remoteKnowledgeSource, /const localEmbedReady = localEmbedSupported === true;/);
  assert.match(
    remoteKnowledgeSource,
    /\{isLocalHostOwner && localEmbedReady && !ownerModelStatus\?\.ready && <button/,
  );
  assert.match(
    knowledgeSource,
    /<RemoteKnowledgeView t=\{t\} localEmbedSupported=\{localEmbedSupported\} \/>/,
  );
  // 按钮被能力门隐藏时，宿主（本机）的状态行必须给出平台解释，而不是让
  // 「尚未下载」悬空；非宿主观看者看到的仍是宿主的真实状态（remoteKbModelMissing）。
  // 平台证明不支持时本地化能力说明优先于后端原始诊断（先能力位、后 error），
  // 顺序反过来就会让诊断文本顶掉用户语言里的解释。
  assert.match(
    remoteKnowledgeSource,
    /\{isLocalHostOwner && !localEmbedReady \? t\.kbEmbedUnsupported : \(ownerModelStatus\?\.error \|\|/,
  );
});

test('the web kb gate attributes the blocker to the desktop app, not the platform', () => {
  // web 客户端无法安装本地模型，能力快照永远缺失；但阻塞通常只是「宿主
  // 桌面端尚未安装模型」——宿主平台本身可能是支持的。知识库门与撰写器
  // 挂载引导必须走 isWeb 分支归因到桌面端（kbEmbedWebTitle/Desc），桌面
  // fail-closed 窗口与 loongarch64 平台保持平台文案（kbEmbedUnsupported）。
  for (const [name, source] of [['KnowledgeView', knowledgeSource], ['composer', composerControlsSource]]) {
    assert.match(
      source,
      /isWeb \? t\.kbEmbedWebTitle : t\.kbEmbedUnsupported/u,
      `${name} must route the no-capability copy through the web attribution branch`,
    );
  }
  assert.match(
    knowledgeSource,
    /\(localEmbedSupported \|\| isWeb\)[\s\S]*?t\.kbEmbedWebDesc/u,
    'the web gate must render the desktop-setup explanation where the desktop gate renders its own',
  );
});

test('a proven-unsupported platform opens the full-text knowledge posture', () => {
  // 后端状态携带权威能力位（localEmbedSupported，与命令层下载/装载闸同一来
  // 源）。false = 本设备编译期即无本地嵌入，模型永远无法就绪：知识库必须以
  // 既有全文降级姿态直接可用（可建库/导入/挂载，kb_search 走 FTS），而不是
  // 被永久锁死在下载门后。字段缺失（旧快照/mock/能力未知）按未知 → 维持既
  // 有模型门（fail closed 只对"放行"方向反转：这里要求严格 === false）。
  assert.match(
    knowledgeSource,
    /const platformEmbedUnsupported = !!\(effectiveKbModel && effectiveKbModel\.localEmbedSupported === false\);/,
    'KnowledgeView must derive the posture from the backend status capability bit',
  );
  assert.match(
    knowledgeSource,
    /const modelUsable = \(modelInstalled && \(modelReady \|\| modelDeferred\)\) \|\| platformEmbedUnsupported;/,
    'the proven-unsupported platform must open the library (full-text posture) instead of the download gate',
  );
  assert.match(
    composerControlsSource,
    /const platformEmbedUnsupported = !!\(modelStatus && modelStatus\.localEmbedSupported === false\);/,
    'the composer must read the capability bit from the refreshed model status',
  );
  assert.match(
    composerControlsSource,
    /const modelBlocked = !platformEmbedUnsupported && \(modelMissing \|\| modelNotReady\);/,
    'local collection mounting must stay available on a proven-unsupported platform',
  );
});

test('deliverables index discloses unscannable session records instead of rendering a silent partial list', async () => {
  // refreshOutputs consumes the command's { rows, skipped } shape: the
  // skipped list (session records over the scan cap, unreadable, or
  // unparseable) is the only signal that the listing is incomplete —
  // defaulting the result to an array hid it (round-4 review).
  assert.match(knowledgeSource, /Array\.isArray\(res\.rows\)/);
  assert.match(knowledgeSource, /Array\.isArray\(res\.skipped\)/);
  assert.match(knowledgeSource, /setOutputsSkipped\(nextSkipped\)/);
  // The notice renders on the outputs tab whenever loaded work has skips —
  // including above the "empty" state, which must not read as a clean bill.
  assert.match(knowledgeSource, /outputsLoaded && outputsSkipped\.length > 0/);
  assert.match(knowledgeSource, /t\.kbOutSkippedNotice\(outputsSkipped\.length\)/);
  // The copy is tri-language via the shared i18n module (no zh-only literal).
  for (const lang of ['zh', 'en', 'ja']) {
    const source = await readFile(new URL(`../src/shared/i18n/${lang}.js`, import.meta.url), 'utf8');
    assert.match(source, /kbOutSkippedNotice: \(n\) =>/);
  }
});

test('a rejected deliverables refresh renders an error with retry over the last successful table', async () => {
  // A total scan failure (unreadable sessions root, transport down) must
  // not flatten into a successful empty index: refreshOutputs re-lists the
  // retained cache (the sig compare then no-ops, keeping the last
  // successful table) and raises the scan-error state; the localized
  // banner with a retry action renders above the same branches (round-7
  // review P2).
  assert.match(knowledgeSource, /const scanFailed = !res;/);
  assert.match(knowledgeSource, /scanFailed \? kbCache\.outputs :/);
  assert.match(knowledgeSource, /setOutputsScanError\(scanFailed\)/);
  assert.match(knowledgeSource, /\{outputsScanError && \(/);
  assert.match(knowledgeSource, /\{t\.kbOutScanError\}/);
  assert.match(knowledgeSource, /onClick=\{\(\) => refreshOutputs\(\)\}[^>]*>\{t\.kbOutRetry\}/);
  for (const lang of ['zh', 'en', 'ja']) {
    const source = await readFile(new URL(`../src/shared/i18n/${lang}.js`, import.meta.url), 'utf8');
    assert.match(source, /kbOutScanError: '/);
    assert.match(source, /kbOutRetry: '/);
  }
});

test('partial spreadsheet indexing surfaces in the shared KB upload and replace results', async () => {
  const { dict } = await import('./helpers/i18n-all.js');
  const keys = [
    'remoteKbUploadPartial',
    'remoteKbUploadExistingPartial',
    'remoteKbUploadPartialSummary',
    'remoteKbReplacedPartial',
  ];
  await Promise.all(['zh', 'en', 'ja'].map(async (lang) => {
    for (const key of keys) {
      assert.equal(typeof dict[lang][key], 'string', `${lang}.${key} must be a string`);
      assert.ok(dict[lang][key].length > 0, `${lang}.${key} must not be empty`);
    }
    assert.ok(dict[lang].remoteKbUploadPartialSummary.includes('{count}'));
    const localeSource = await readFile(new URL(`../src/shared/i18n/${lang}.js`, import.meta.url), 'utf8');
    for (const key of keys) {
      const count = localeSource.split(`${key}:`).length - 1;
      assert.equal(count, 1, `${lang} must define ${key} exactly once`);
    }
  }));

  // ready + non-empty parseWarnings classifies as partial (and duplicate_partial),
  // shared by upload finalization and polling, never rendered as plain success.
  assert.match(remoteKnowledgeSource, /function classifyUploadedDocument\(document, duplicate\)/);
  assert.match(remoteKnowledgeSource, /Array\.isArray\(document\?\.parseWarnings\) && document\.parseWarnings\.length > 0/);
  assert.match(remoteKnowledgeSource, /'duplicate_partial'/);
  assert.match(remoteKnowledgeSource, /status: classifyUploadedDocument\(document, duplicate\)/);
  assert.match(remoteKnowledgeSource, /status: classifyUploadedDocument\(document, item\.status === 'duplicate_pending'\)/);
  assert.match(remoteKnowledgeSource, /warning: uploadedPartialWarning\(document\)/);
  // Tooltips surface all warnings joined, not only parseWarnings[0].
  assert.match(remoteKnowledgeSource, /document\.parseWarnings\.filter\(Boolean\)\.join\('\\n'\)/);
  assert.match(remoteKnowledgeSource, /title=\{item\.warning\}/);
  // Partial ready rows show the partial label instead of Available next to the amber dot.
  assert.match(remoteKnowledgeSource, /t\.remoteKbUploadPartial : documentStatusLabel\(document\.status\)/);
  assert.match(remoteKnowledgeSource, /partial: t\.remoteKbUploadPartial/);
  assert.match(remoteKnowledgeSource, /duplicate_partial: t\.remoteKbUploadExistingPartial/);
  assert.match(remoteKnowledgeSource, /t\.remoteKbUploadPartialSummary\.replace\('\{count\}'/);
  assert.match(remoteKnowledgeSource, /partial \? t\.remoteKbReplacedPartial : t\.remoteKbReplaced/);
});

test('local L1 partial-index notice renders localized title and tail over document-derived warnings', async () => {
  const { dict } = await import('./helpers/i18n-all.js');
  for (const lang of ['zh', 'en', 'ja']) {
    assert.equal(typeof dict[lang].kbImportPartialTitle, 'string');
    assert.ok(dict[lang].kbImportPartialTitle.length > 0);
    assert.equal(typeof dict[lang].kbImportPartialMore, 'string');
    assert.ok(dict[lang].kbImportPartialMore.includes('{count}'), `${lang}.kbImportPartialMore interpolates {count}`);
  }

  const bannerStart = knowledgeSource.indexOf('data-testid="kb-import-partial-warning"');
  assert.ok(bannerStart > 0, 'local partial warning banner exists');
  const banner = knowledgeSource.slice(Math.max(0, bannerStart - 300), bannerStart + 1100);
  assert.match(banner, /Array\.isArray\(idx\.partialWarnings\)/);
  assert.match(banner, /\{t\.kbImportPartialTitle\}/);
  assert.match(banner, /t\.kbImportPartialMore\.replace\('\{count\}', \(\) => String\(idx\.partialWarningsMore\)\)/);
  assert.doesNotMatch(banner, /\.\.\.and /);

  const importJobsSource = await readFile(
    new URL('../src-tauri/src/features/knowledge/import_jobs.rs', import.meta.url),
    'utf8',
  );
  assert.match(importJobsSource, /fn load_partial_warnings\(/);
  assert.match(importJobsSource, /partial_warnings_more/);
  assert.match(importJobsSource, /total\.saturating_sub\(PARTIAL_WARNINGS_KEEP\)/);
  assert.doesNotMatch(importJobsSource, /partially indexed file\(s\)/);
});
