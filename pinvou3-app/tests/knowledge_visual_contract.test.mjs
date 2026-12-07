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
  // Official 在 Community 基线之上为该视图新增了 embedded prop(产出物内嵌渲染)。
  // #566 合并后形态适配:唯一挂载点(KnowledgeView 的 remote 子页)恒为嵌入式,
  // 合并视图按 embedded=true 写死类名并把 data-embedded="true" 固化为外部契约
  // (kb_smoke 消费),embedded prop 与门控 prop 的存续断言相应更新。
  assert.match(remoteKnowledgeSource, /function RemoteKnowledgeView\(\{ t, localEmbedSupported \}\)/);
  assert.match(remoteKnowledgeSource, /data-embedded="true"/);
  assert.match(remoteKnowledgeSource, /className=\{`w-full \$\{ink\}`\}/);
  assert.match(remoteKnowledgeSource, /const localEmbedReady = localEmbedSupported === true;/);
  assert.match(
    remoteKnowledgeSource,
    /\{isLocalHostOwner && localEmbedReady && !ownerModelStatus\?\.ready && <button/,
  );
  // 移植版挂载点恒为嵌入式：KnowledgeView 的 remote 子页渲染时额外传
  // embedded（RemoteKnowledgeView 内类名按嵌入形态写死，data-embedded="true"
  // 为 kb_smoke 钉住的外部契约），锚点随之带上该 prop。
  assert.match(
    knowledgeSource,
    // embedded 布局在 RemoteKnowledgeView 内部硬编码（组件不收 embedded 形参——round-9 清理：调用点不再透传无人消费的 prop）。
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
  // 后端 ready + parseWarnings 非空 = 可检索但不完整(如被跳过的工作表)。
  // 分类器必须给 partial 状态而不是普通 success,轮询与上传两处共用;
  // 行内呈现告警详情与 amber 徽标,汇总文案单列,替换成功文案区分完整/部分
  // (remote-PR review P2: 部分索引不得伪装成无声成功)。
  assert.match(
    remoteKnowledgeSource,
    /const partial = Array\.isArray\(document\?\.parseWarnings\) && document\.parseWarnings\.length > 0;/,
  );
  assert.match(
    remoteKnowledgeSource,
    /document\?\.status === 'ready' \? \(partial \? 'partial' : 'success'\)/,
  );
  assert.match(remoteKnowledgeSource, /base === 'partial' \? 'duplicate_partial'/);
  assert.match(remoteKnowledgeSource, /function uploadedPartialWarning\(document\)/);
  assert.match(remoteKnowledgeSource, /warning: uploadedPartialWarning\(document\)/);
  assert.match(remoteKnowledgeSource, /\{item\.warning && <p /);
  assert.match(remoteKnowledgeSource, /partial: t\.remoteKbUploadPartial, duplicate_partial: t\.remoteKbUploadExistingPartial/);
  assert.match(remoteKnowledgeSource, /t\.remoteKbUploadPartialSummary\.replace\('\{count\}'/);
  assert.match(
    remoteKnowledgeSource,
    /text: partial \? t\.remoteKbReplacedPartial : t\.remoteKbReplaced/,
  );
  for (const lang of ['zh', 'en', 'ja']) {
    const source = await readFile(new URL(`../src/shared/i18n/${lang}.js`, import.meta.url), 'utf8');
    assert.match(source, /remoteKbUploadPartial:\s*'/);
    assert.match(source, /remoteKbUploadExistingPartial:\s*'/);
    assert.match(source, /remoteKbUploadPartialSummary:\s*'/);
    assert.match(source, /remoteKbReplacedPartial:\s*'/);
  }
});
