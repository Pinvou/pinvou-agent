// Web 文本产物预览/编辑错误 → 本地化指引契约:稳定码映射(shared/artifact-utils.js)、
// 三语 i18n 键齐全(shared/i18n/{zh,en,ja}.js artifactPreview.*)、消费入口接线
// (artifact-preview.js catch 附加 errorCode,命中时渲染键文案、裸码不再直显)。
// 语义表对齐 platform/web/bridge.js 既有 artifact 错误码映射。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { artifactErrorCode, artifactErrorText } from '../src/shared/artifact-utils.js';

const readSource = (...parts) =>
  readFileSync(fileURLToPath(new URL(`../${parts.join('/')}`, import.meta.url)), 'utf8');

test('web stable codes map to the shared i18n artifactPreview keys', () => {
  // 纯码(Web RPC 拒绝体)与带后缀链(防御性前缀匹配)都命中。
  assert.equal(artifactErrorCode('web_artifact_too_large'), 'artifactTooLarge');
  assert.equal(artifactErrorCode('web_artifact_preview_too_large'), 'artifactPreviewTooLarge');
  assert.equal(artifactErrorCode('web_artifact_edit_too_large'), 'artifactEditTooLarge');
  assert.equal(artifactErrorCode('web_artifact_read_failed'), 'artifactReadFailed');
  assert.equal(artifactErrorCode('web_session_read_artifact_chunk_failed'), 'artifactReadFailed');
  assert.equal(artifactErrorCode('web_session_artifact_access_failed'), 'artifactReadFailed');
  assert.equal(
    artifactErrorCode(new Error('web_artifact_too_large')),
    'artifactTooLarge',
    'Web RPC wraps rejections in Error; the message must be unwrapped',
  );
});

test('unknown codes and raw desktop chains return undefined, never a fabricated key', () => {
  // 裸码不再直显的前提:未知码/桌面链路无 errorCode,消费方维持原兜底渲染。
  assert.equal(artifactErrorCode('web_session_chat_failed'), undefined);
  assert.equal(artifactErrorCode('读取失败: /Users/alice/.pinvou3/...'), undefined);
  assert.equal(artifactErrorCode('web_artifact_too_larg'), undefined);
  assert.equal(artifactErrorCode(''), undefined);
  assert.equal(artifactErrorCode(null), undefined);
});

test('the four guidance label keys exist in all three locales', () => {
  for (const locale of ['zh', 'en', 'ja']) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    for (const key of [
      'artifactTooLarge',
      'artifactPreviewTooLarge',
      'artifactEditTooLarge',
      'artifactReadFailed',
    ]) {
      assert.match(source, new RegExp(`${key}\\s*:`), `${locale} is missing artifactPreview key ${key}`);
    }
  }
});

test('guidance copy keeps the read-failure fallback semantics in every locale', () => {
  const expectations = {
    zh: ['桌面端无法读取'],
    en: ['could not be read'],
    ja: ['読み取れませんでした'],
  };
  for (const [locale, needles] of Object.entries(expectations)) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    for (const needle of needles) {
      assert.ok(source.includes(needle), `${locale} guidance copy is missing ${needle}`);
    }
  }
});

test('over-limit guidance names the open action users can find in the current view', () => {
  // 2026-11-28 评审 P3：超限指引让用户「下载已保存的版本」，但产物面板
  // （全屏与侧栏）里取用已保存版本的操作都叫「打开」（t.apBtnOpen，两处
  // 都走 openArtifactExternal），当前视图找不到「下载」这个操作名。三语
  // 文案必须与界面一致，且不得再指向不存在的下载动作。
  const expectations = {
    zh: { present: '请改为打开已保存的版本', absent: '请改为下载已保存的版本' },
    en: { present: 'Open the saved copy instead', absent: 'Download the saved copy' },
    ja: { present: '保存済みのバージョンを開いてください', absent: '保存済みのバージョンをダウンロード' },
  };
  for (const [locale, { present, absent }] of Object.entries(expectations)) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    for (const key of [
      'artifactTooLarge',
      'artifactPreviewTooLarge',
      'artifactEditTooLarge',
      'artifactEditTooLargeSave',
    ]) {
      // 合并后 i18n 词典把 artifact 组文案收进嵌套 Object.assign(dictX.artifactPreview,
      // { key: "…" }) 双引号形态；提取正则兼收两种引号与空格。
      const hit = source.match(new RegExp(`${key}:\\s*['"]([^'"]*)['"]`));
      assert.ok(hit, `${locale}.${key} must exist`);
      assert.ok(hit[1].includes(present), `${locale}.${key} must name the open action: ${hit[1]}`);
      assert.ok(!hit[1].includes(absent), `${locale}.${key} must not name a download action the view lacks: ${hit[1]}`);
    }
  }
});

test('artifact-preview attach point wires errorCode without losing the raw error', () => {
  const source = readSource('src', 'features', 'artifacts', 'artifact-preview.js');
  assert.match(
    source,
    /catch \(error\) \{[\s\S]*?artifactErrorCode\(message\)[\s\S]*?errorCode \? \{ error: message, errorCode \} : \{ error: message \}/,
    'the catch must attach errorCode while preserving the raw error text',
  );
});

test('the four consumers render the localized label on errorCode hits and keep the raw fallback', () => {
  // ArtifactsPanel / FilePreviewModal:errorCode 命中 → artifactPreview.* 文案,
  // 否则回落 readFail/readFailed(裸码直显路径已消失)。
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  assert.match(
    panel,
    /pv\.errorCode && t\.artifactPreview\?\.\[pv\.errorCode\]\) \|\| t\.apReadFail\(pv\.error\)/,
  );
  const modal = readSource('src', 'features', 'artifacts', 'FilePreviewModal.jsx');
  assert.match(
    modal,
    /preview\.errorCode && labels\[preview\.errorCode\]\) \|\| labels\.readFailed\(preview\.error\)/,
  );
  // EditableMarkdownPreview:保存错误状态行走同一映射。
  const editable = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(
    editable,
    /t\?\.artifactPreview\?\.\[artifactErrorCode\(errorText\)\]/,
  );
  assert.match(editable, /errorCodeLabel \|\| errorText/);
  // KnowledgeView:fallback 产物附 errorCode(贴片不渲染错误文本,数据层接线)。
  const knowledge = readSource('src', 'features', 'knowledge', 'KnowledgeView.jsx');
  assert.match(knowledge, /errorCode: artifactErrorCode\(e\)/);
});

test('editor error text keeps the classification for actual Error shapes (round-14 review)', () => {
  // 评审场景：Web 桥拒绝是标准 Error 对象——旧实现先 String(error) 得到
  // "Error: web_artifact_edit_too_large"，前缀让稳定码 startsWith 失配，
  // 用户错过「改用下载」指引。save 与 reload 两条路径都必须经
  // artifactErrorText 归一化后再查码。
  const saveError = new Error('web_artifact_edit_too_large');
  assert.equal(artifactErrorText(saveError), 'web_artifact_edit_too_large');
  assert.equal(artifactErrorCode(artifactErrorText(saveError)), 'artifactEditTooLarge');
  const reloadError = new Error('web_artifact_read_failed');
  assert.equal(artifactErrorText(reloadError), 'web_artifact_read_failed');
  assert.equal(artifactErrorCode(artifactErrorText(reloadError)), 'artifactReadFailed');
  // 回归对照：带 "Error: " 前缀的裸串确实失配（这正是修复前编辑器的行为）。
  assert.equal(artifactErrorCode('Error: web_artifact_edit_too_large'), undefined);
  // 编辑器源码钉：save 错误路径经 artifactErrorText。重读故障自 P2-⑤ 起
  // 不再进编辑器错误态（read_failed 由面板横幅呈现），全文仅保存路径一处。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  const occurrences = editor.match(/setErrorText\(artifactErrorText\(e\)\)/g) || [];
  assert.equal(occurrences.length, 1,
    'only the save error path normalizes via artifactErrorText; read failures surface as the panel banner');
  assert.doesNotMatch(editor, /setErrorText\(String\(e\)\)/,
    'raw String(e) would lose the stable-code classification');
});

test('over-limit guidance names the saved copy in all three locales (round-14 review)', () => {
  for (const [locale, marker] of [['zh', '已保存的版本'], ['en', 'saved copy'], ['ja', '保存済みのバージョン']]) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    for (const key of ['artifactTooLarge', 'artifactPreviewTooLarge', 'artifactEditTooLarge']) {
      // 合并后 i18n 词典把 artifact 组文案收进嵌套 Object.assign(dictX.artifactPreview,
      // { key: "…" }) 双引号形态；提取正则兼收两种引号与空格。
      const hit = source.match(new RegExp(`${key}:\\s*['"]([^'"]*)['"]`));
      assert.ok(hit, `${locale}.${key} must exist`);
      assert.ok(hit[1].includes(marker), `${locale}.${key} must name the saved copy: ${hit[1]}`);
    }
  }
});

// ── 2026-11-27 评审：重读路径区分读取故障与编辑冲突（P2-2/4 第二轮）──

test('the reload controller rechecks the file and draft after both async waits', () => {
  // 上一轮的复核在读完文本后做，随后还会等待 artifactInfo()：这个窗口里
  // 落地的新输入仍可能被重读结果覆盖，且复核漏掉尚未转成 Markdown 的
  // 编辑区输入。控制器必须在两个等待都结束之后、应用之前核对「当前文件」
  // 与「当前草稿」（含 domPending）。
  const controller = readSource('src', 'features', 'artifacts', 'markdown-reload-controller.mjs');
  const readAt = controller.indexOf('const text = await readText(before.path);');
  const infoAt = controller.indexOf('info = (await fetchInfo(before.path))');
  const pathAt = controller.indexOf("if (now.path !== before.path) return 'stale';");
  const draftAt = controller.indexOf('if (now.domPending || now.dirty) return false;');
  const adoptAt = controller.indexOf('adopt(text || \'\', info);');
  assert.ok(readAt > 0, 'the read must be awaited');
  assert.ok(infoAt > readAt, 'the info fetch must be awaited after the read');
  assert.ok(pathAt > infoAt, 'the current-file recheck must follow both waits');
  assert.ok(draftAt > pathAt, 'the draft recheck (incl. domPending) must follow the file recheck');
  assert.ok(adoptAt > draftAt, 'the adoption must run only after both rechecks pass');
  // 入口即脏（含编辑区输入）不做重读；强制度过入口检查后仍受复核约束。
  assert.match(controller, /if \(!force && \(before\.domPending \|\| before\.dirty\)\) return false;/);
});

test('the editor delegates reloadFromDisk to the controller with current-path state', () => {
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(editor, /import \{ createMarkdownReload \} from '\.\/markdown-reload-controller\.mjs';/,
    'the reload flow must be the shared controller');
  assert.match(editor, /const artifactPathRef = useRef\(artifact\?\.path \|\| null\);/,
    'the current artifact path must be tracked for the stale check');
  // useCallback 首参必须是内联函数表达式（react-compiler 校验），工厂调用
  // 移入箭头体内按调用时创建；控制器状态全在稳定槽里，委托契约不变。
  // 修复波把 useCallback 依赖数组改为 [applyMarkdownToDom, initialInfo,
  // notifySeqRef, onReloaded]：路径过期核对走 artifactPathRef + 换文件重挂
  // effect 的代际/保存版本推进，artifact?.path 无需再进依赖；工厂按调用
  // 创建、快照读实时 ref，依赖收缩不改变任何可观察行为。切片锚点随之
  // 更新，并加解析守卫——锚点改名会让 indexOf 返回 -1、切片吞到文件尾，
  // 下面的 doesNotMatch 就会误吞别处副本而空转放行。
  const start = editor.indexOf('const reloadFromDisk = useCallback((...args) => createMarkdownReload(');
  assert.ok(start > 0, 'reloadFromDisk must delegate to the controller');
  const reloadEndNeedle = ')(...args), [applyMarkdownToDom, initialInfo, notifySeqRef, onReloaded]';
  const reloadEnd = editor.indexOf(reloadEndNeedle, start);
  assert.ok(reloadEnd > start,
    'the delegation dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const body = editor.slice(start, reloadEnd);
  assert.match(body, /domPending: pendingDomEditRef\.current/,
    'the snapshot must expose unprojected DOM edits');
  assert.match(body, /dirty: latestDraftRef\.current !== lastSavedRef\.current/);
  assert.match(body, /path: artifactPathRef\.current/);
  // 重读恢复的是干净状态：不得把磁盘文本登记进未保存草稿缓存（P2-3）。
  assert.doesNotMatch(body, /rememberMarkdownDraft/,
    'the reload adoption must not register disk text as an unsaved draft');
});

test('read failures always surface as read_failed and never reach a save-failed state', () => {
  // 2026-11-28 评审 P2-⑤：读取故障没有「保存」语义。旧实现按编辑器是否脏
  // 分流——等待窗口内落地的编辑让读错误呈现「保存失败」并把面板转入冲突
  // 提示；修复后 catch 一律返回 'read_failed'，reportReadError 分支删除，
  // 未保存编辑保持自身的脏状态（由草稿流程呈现，面板保留重试入口）。
  const controller = readSource('src', 'features', 'artifacts', 'markdown-reload-controller.mjs');
  // 内层 fetchInfo 也有同形 catch：定位最后一段（外层读取 catch）。
  // 修复波去掉未使用的 catch 形参（lint），catch 子句改为无绑定形态；
  // lastIndexOf 仍隔离出外层读取 catch，保护意图不变。
  const catchAt = controller.lastIndexOf('} catch {');
  assert.ok(catchAt > 0, 'the read failure must be caught in the controller');
  const catchBody = controller.slice(catchAt);
  assert.match(catchBody, /return 'read_failed';/,
    'the read failure must surface as read_failed');
  assert.ok(!catchBody.includes('dirty'),
    'the read-failure presentation must not branch on editor dirtiness');
  assert.ok(!controller.includes('reportReadError'),
    'the save-failed error leg must be gone from the controller');
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.ok(!editor.includes('reportReadError'),
    'the editor must stop wiring a save-failed leg into the reload controller');
});

test('the reload controller constrains commits with an editor-owned generation slot', () => {
  // 2026-11-28 评审 P2-②（第一轮）+ P2-①（第二轮）：同文件两次读取都通过
  // 路径与干净状态核对时，先开始、后完成的读取仍会覆盖已采用结果——代际
  // 令牌必须在提交点共同约束。令牌不能放在工厂闭包里：面板每次渲染都会
  // 创建新的重读回调、编辑器随之更换控制器，闭包代际即重置失效；必须由
  // 调用方（编辑器实例）传入稳定槽（useRef），跨重渲共享同一代际。
  const controller = readSource('src', 'features', 'artifacts', 'markdown-reload-controller.mjs');
  const slotDeclAt = controller.indexOf('const generation = generationRef || { current: 0 };');
  assert.ok(slotDeclAt > 0, 'the generation counter must live in a caller-provided stable slot');
  assert.ok(controller.includes('generationRef'), 'the caller must hand in the editor-owned slot');
  assert.doesNotMatch(controller, /let generation = 0;/,
    'a factory-closure counter resets whenever the panel re-render swaps the controller');
  const bumpAt = controller.indexOf('const gen = ++generation.current;');
  assert.ok(bumpAt > slotDeclAt, 'each started read must take a generation token');
  // 提交点：两个等待之后、应用之前依次核对代际、当前文件与保存版本；入口
  // 即被拒绝的调用（在取令牌之前返回）不计代。
  const adoptAt = controller.indexOf("adopt(text || '', info);");
  const staleCommitAt = controller.indexOf("if (gen !== generation.current) return 'stale';");
  const savedCommitAt = controller.indexOf("if (now.savedVersion !== before.savedVersion) return 'stale';");
  const catchAt = controller.lastIndexOf('} catch {');
  assert.ok(staleCommitAt > bumpAt, 'the token must be taken when the read starts');
  assert.ok(staleCommitAt < adoptAt, 'the commit must be generation-gated before adoption');
  assert.ok(savedCommitAt > staleCommitAt && savedCommitAt < adoptAt,
    'a save committed during the waits must void the outdated read before adoption');
  const catchBody = controller.slice(catchAt);
  assert.match(catchBody, /if \(gen !== generation\.current\) return 'stale';/,
    'a superseded read that fails must stay silent');
  assert.match(catchBody, /if \(now\.savedVersion !== before\.savedVersion\) return 'stale';/,
    'a save during a failed read must stay silent too');
  const entryAt = controller.indexOf('if (!force && (before.domPending || before.dirty)) return false;');
  assert.ok(entryAt < bumpAt, 'entry-rejected calls must not consume a generation');
});

test('the editor owns the generation slot and advances the save version at its commit points', () => {
  // 2026-11-28 评审 P2-①② 第二轮：代际槽与保存版本号都必须是编辑器实例
  // 持有的 ref——跨面板重渲存续；换文件重挂 effect 推进两者（作废旧选择
  // 的在途读取、使早于重挂启动的读取按过期作废）；保存提交推进保存版本，
  // 供控制器在应用前核对等待窗口内是否发生过保存。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(editor, /const reloadGenerationRef = useRef\(0\);/,
    'the generation slot must be a ref owned by the mounted editor instance');
  assert.match(editor, /const savedVersionRef = useRef\(0\);/,
    'the save version must be a ref owned by the mounted editor instance');
  const mount = editor.indexOf('useEffect(() => {\n    const text = initialText || \'\';');
  assert.ok(mount > 0, 'the remount effect must exist');
  const mountEnd = editor.indexOf('}, [artifact?.path, applyMarkdownToDom]);', mount);
  assert.ok(mountEnd > mount,
    'the remount effect dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const mountBody = editor.slice(mount, mountEnd);
  assert.match(mountBody, /reloadGenerationRef\.current \+= 1;/,
    'a selection change must void in-flight reads of the previous selection');
  assert.match(mountBody, /savedVersionRef\.current \+= 1;/,
    'rebasing the save baseline must advance the save version');
  const reloadAt = editor.indexOf('const reloadFromDisk = useCallback((...args) => createMarkdownReload(');
  // 切片锚点与上方兄弟测试同步：依赖数组已改为 [applyMarkdownToDom,
  // initialInfo, notifySeqRef, onReloaded]，旧锚点会 indexOf 返回 -1、切片
  // 吞到文件尾，下面的 match 只靠全文件唯一字符串碰巧命中而空转放行。
  // 加解析守卫，锚点改名时显式失败。
  const reloadEnd = editor.indexOf(')(...args), [applyMarkdownToDom, initialInfo, notifySeqRef, onReloaded]', reloadAt);
  assert.ok(reloadEnd > reloadAt,
    'the reload delegation dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const reloadBody = editor.slice(reloadAt, reloadEnd);
  assert.match(reloadBody, /generationRef: reloadGenerationRef,/,
    're-render-swapped controllers must share one generation slot');
  assert.match(reloadBody, /savedVersion: savedVersionRef\.current,/,
    'the snapshot must expose the save version for the commit-time check');
  const saveNowAt = editor.indexOf('const saveNow = useCallback');
  assert.ok(saveNowAt > 0, 'saveNow must exist');
  const saveEnd = editor.indexOf('}, [artifact?.path', saveNowAt);
  assert.ok(saveEnd > saveNowAt,
    'the saveNow dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const saveBody = editor.slice(saveNowAt, saveEnd);
  // CodeQL js/redos（P1）：原正则 (?:\s*\/\/[^\n]*)*\s*\n\s* 的嵌套量词存在
  // 多项式回溯，改为 indexOf 定位 + 逐行校验：基线写入与版本推进之间只允许
  // 空白行和 // 注释行，且版本推进必须换行起句——与原正则语义一致。
  const baselineWrite = 'lastSavedRef.current = content;';
  const versionBump = 'savedVersionRef.current += 1;';
  const baselineWriteAt = saveBody.indexOf(baselineWrite);
  const versionBumpAt = saveBody.indexOf(versionBump, baselineWriteAt);
  assert.ok(baselineWriteAt >= 0 && versionBumpAt > baselineWriteAt,
    'the save commit point must advance the save version');
  const betweenLines = saveBody
    .slice(baselineWriteAt + baselineWrite.length, versionBumpAt)
    .split('\n');
  assert.ok(betweenLines.length > 1,
    'the save commit point must advance the save version');
  for (const line of betweenLines) {
    const trimmed = line.trim();
    assert.ok(trimmed === '' || trimmed.startsWith('//'),
      'only comments may sit between the baseline write and the version bump');
  }
});

test('the save commit advances the baseline and version at write confirmation, before the metadata await', () => {
  // 2026-11-28 评审 P2-② 第四轮：旧口径在保存侧 artifactInfo 返回后才推进
  // 保存版本——两侧元信息倒序返回（重读侧先返回）时，重读的提交核对看到
  // 的仍是旧版本号；用户此时已把草稿编辑回旧基线的话，脏检查同样通过，
  // 旧正文被采用替换可见内容，并被随后的保存结算当作待保存草稿续记
  // （rebase）。写入确认即落定磁盘内容，保存基线与版本必须在等待保存侧
  // 元信息之前推进。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  const saveNowAt = editor.indexOf('const saveNow = useCallback');
  assert.ok(saveNowAt > 0, 'saveNow must exist');
  const saveEnd = editor.indexOf('}, [artifact?.path', saveNowAt);
  assert.ok(saveEnd > saveNowAt,
    'the saveNow dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const saveBody = editor.slice(saveNowAt, saveEnd);
  const writeAt = saveBody.indexOf('await bridge.artifacts.writeArtifactText(artifact.path, content);');
  const baselineAt = saveBody.indexOf('lastSavedRef.current = content;');
  const bumpAt = saveBody.indexOf('savedVersionRef.current += 1;');
  const infoAt = saveBody.indexOf('await bridge.artifacts.artifactInfo(artifact.path);');
  assert.ok(writeAt > 0, 'the write must be awaited');
  assert.ok(infoAt > writeAt, 'the save-side metadata must be fetched after the write');
  assert.ok(baselineAt > writeAt, 'the save baseline must advance on write confirmation');
  assert.ok(bumpAt > baselineAt, 'the version bump must accompany the baseline advance');
  assert.ok(bumpAt < infoAt,
    'the version must already be advanced before the metadata await: a reload whose metadata returns first must observe the bump');
});

test('editor flush wiring gates the panel delivery on the settled flush check', () => {
  // 2026-11-28 评审 P2-③ 第二轮：flush（关闭/切换前的兜底保存）写的是发起
  // 那一刻的快照；写入等待窗口内继续输入时最新草稿并未落盘——把 saveNow
  // 原样当 flush 会让关闭/切换带着未保存内容继续。flush 必须在写入确成后
  // 按同一落定口径（复用保存确认计划）重新核对当前草稿。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  const handleAt = editor.indexOf('useImperativeHandle(ref, () => ({');
  assert.ok(handleAt > 0, 'the imperative handle must exist');
  const handleEnd = editor.indexOf('}), [saveNow, reloadFromDisk]);', handleAt);
  assert.ok(handleEnd > handleAt,
    'the imperative handle dep-array anchor must resolve (a vacuous slice would pass on unrelated copies)');
  const body = editor.slice(handleAt, handleEnd);
  assert.doesNotMatch(body, /flush: saveNow,/,
    'returning saveNow verbatim reports success for an earlier snapshot');
  assert.match(body, /flush: async \(\) => isMarkdownFlushSettled\(\{/);
  assert.match(body, /saveOk: await saveNow\(\),/);
  assert.match(body, /draftAdvanced: latestDraftRef\.current !== lastSavedRef\.current,/);
  assert.match(body, /domPending: pendingDomEditRef\.current,/);
  assert.match(editor, /import \{ isMarkdownFlushSettled, mayDiscardMarkdownDraft, settleMarkdownSaveOutcome \} from '\.\/markdown-save-confirmation\.mjs';/,
    'the flush verdict must reuse the settlement plan module');
});

test('the panel maps reload results by value and offers retry', () => {
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  assert.match(panel, /import \{ mapMarkdownReloadResult \} from '\.\/markdown-reload-result\.mjs';/,
    'the mapping must be the shared value-exact mapper');
  assert.doesNotMatch(panel, /=== 'read_failed' \? 'read_failed' : 'modified'/,
    'inline truthy ternaries are exactly the bug shape this replaces');
  const helperAt = panel.indexOf('function applyMarkdownReloadOutcome(result)');
  assert.ok(helperAt > 0, 'a single outcome applier must exist');
  const uses = panel.match(/applyMarkdownReloadOutcome\(/g) || [];
  assert.ok(uses.length >= 3, `watcher and retry must both route through the applier: ${uses.length}`);
  assert.match(panel, /t\.apMdExternalReloadFailed/, 'the read-failure banner copy must be wired');
  assert.match(panel, /t\.apMdReloadRetry/, 'the retry action must be wired');
});

test('reload failure and retry labels exist in all three locales', () => {
  for (const locale of ['zh', 'en', 'ja']) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    for (const key of ['apMdExternalReloadFailed', 'apMdReloadRetry']) {
      assert.match(source, new RegExp(`${key}\\s*:`), `${locale} is missing ${key}`);
    }
  }
});

test('image preview errors keep the shared classification', () => {
  // 图片预览与文本预览同门：标准 Error 先归一化再取码，渲染端命中码时
  // 用本地化指引、未知码维持原兜底；下载动作保留。
  const ladder = readSource('src', 'features', 'artifacts', 'artifact-preview.js');
  assert.match(ladder, /imageError: artifactErrorText\(error\), imageErrorCode: artifactErrorCode\(error\)/);
  assert.doesNotMatch(ladder, /imageError: String\(error\)/,
    'raw String(error) would lose the stable-code classification');
  const modal = readSource('src', 'features', 'artifacts', 'FilePreviewModal.jsx');
  assert.match(modal, /preview\.imageErrorCode && labels\[preview\.imageErrorCode\]\) \|\| labels\.imageReadFailed/);
});

// ── 2026-11-27 评审：桌面写命令的大小拒绝接同一「已保存副本」指引 ──

test('desktop save-size rejection text classifies to the saved-copy guidance', () => {
  // 桌面/IPC 写命令（artifacts.rs write_artifact_text_impl 的 10MiB 上限）
  // 大小拒绝是无稳定码的纯文本（先于远程控制 web_artifact_edit_too_large
  // 存在的更早限制）；Tauri 对 Result<(), String> 以原串拒绝，编辑器 save
  // catch 经 artifactErrorText 归一化后须命中 artifactEditTooLargeSave。
  const text = 'markdown artifact is too large to save';
  assert.equal(artifactErrorText(text), text);
  assert.equal(artifactErrorCode(text), 'artifactEditTooLargeSave');
  assert.equal(artifactErrorCode(new Error(text)), 'artifactEditTooLargeSave',
    'the Error-wrapped shape must land on the same classification');
  assert.equal(artifactErrorCode(`${text}: /path/to/file.md`), 'artifactEditTooLargeSave',
    'prefix matching keeps chained desktop error texts classified');
});

test('the desktop producer string itself stays pinned against silent drift', () => {
  // 上面的用例钉住的是归类「结果」；这里把 Rust 侧的生产者字节也钉住——
  // 否则 artifacts.rs 里的措辞一旦改动，桌面保存大小指引会静默降级为裸
  // 文本回退，而所有测试仍然全绿。
  assert.match(
    readSource('src-tauri', 'src', 'app', 'commands', 'artifacts.rs'),
    /markdown artifact is too large to save/u,
  );
});

test('the desktop save-size guidance key exists in all three locales and names the saved copy', () => {
  for (const [locale, marker] of [['zh', '已保存的版本'], ['en', 'saved copy'], ['ja', '保存済みのバージョン']]) {
    const source = readSource('src', 'shared', 'i18n', `${locale}.js`);
    // 嵌套双引号形态容差（同上）。
    const hit = source.match(/artifactEditTooLargeSave:\s*['"]([^'"]*)['"]/);
    assert.ok(hit, `${locale}.artifactEditTooLargeSave must exist`);
    assert.ok(hit[1].includes(marker), `${locale}.artifactEditTooLargeSave must name the saved copy: ${hit[1]}`);
  }
});

// ── 2026-11-27 评审：全屏↔侧栏切换保留草稿 + 全屏就地下载动作 ──

test('the editor registers the unsaved draft and clears it only on save success', () => {
  // 全屏↔侧栏是 ChatView 的双实例条件渲染：切换即卸载重挂，持续保存失败
  // 时卸载兜底保存救不回草稿。编辑器必须把未落盘草稿（连同磁盘基线）登记
  // 进模块缓存（逐键覆盖），等待 turndown 投影的零宽拨动不登记；保存成功
  // 且确已保存「当前」草稿才清除（P2-3 第二轮：缓存只存未保存内容，基线
  // 取磁盘，写入等待窗口内的新输入留在缓存）。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(editor, /import \{ discardMarkdownDraft, rememberMarkdownDraft \} from '\.\/markdown-draft-cache\.mjs';/,
    'a module-level draft cache must survive panel remounts');
  const saveNow = editor.indexOf('const saveNow = useCallback');
  const saveNowBody = editor.slice(saveNow, editor.indexOf('}, [artifact?.path', saveNow));
  assert.match(
    saveNowBody,
    /rememberMarkdownDraft\(artifact\?\.path, content, lastSavedRef\.current\);/,
    'the in-flight draft (with its disk baseline) must be cached before the write',
  );
  // 2026-11-28 评审 P2-③：确认保存结果必须按写入窗口内的草稿状态定夺——
  // 落盘的是发起保存那一刻的快照，新输入（含未投影的编辑区输入）不得被
  // 旧文本重绘抹掉，也不得呈现「已保存」。处置由纯函数结算驱动；第六轮
  // 收紧参照基线：落定看「当前草稿是否已被本轮写入覆盖」（以活动已保存
  // 基线为参照，与 flush 同口径）——写入确认后重读采用的新磁盘内容不得
  // 被当成「未保存输入」误报，也不得以过期快照续记缓存基线或回填面板。
  assert.match(
    saveNowBody,
    /const plan = settleMarkdownSaveOutcome\(\{\s*\n\s*draftAdvanced: latestDraftRef\.current !== lastSavedRef\.current,\s*\n\s*domPending: pendingDomEditRef\.current,\s*\n\s*reloadedSinceWrite: reloadGenerationRef\.current !== reloadGenAtWrite,\s*\n\s*\}\);/,
    'the save settlement must consult the draft advance (live baseline), unprojected input and newer-reload suppression',
  );
  assert.match(
    saveNowBody,
    /if \(mayDiscardMarkdownDraft\(\{[\s\S]*?draftSettled: plan\.draftSettled,[\s\S]*?discardMarkdownDraft\(artifact\?\.path\);/,
    'the cache clears only when the write saved the current draft on the live editor instance',
  );
  assert.match(
    saveNowBody,
    /\} else if \(plan\.rebaseDraft\) \{[\s\S]*?rememberMarkdownDraft\(artifact\?\.path, latestDraftRef\.current, content\);/,
    'a draft that advanced during the write must be rebased onto the saved content',
  );
  assert.match(
    saveNowBody,
    /setSaveState\(plan\.saveState\);/,
    'the saved/dirty presentation must follow the confirmation plan',
  );
  const redrawGateAt = saveNowBody.indexOf('if (plan.redraw) {');
  const redrawAt = saveNowBody.indexOf('applyMarkdownToDomRef.current?.(latestDraftRef.current);');
  assert.ok(redrawGateAt > 0, 'the redraw must be gated on a settled draft');
  assert.ok(redrawAt > redrawGateAt,
    'the old snapshot redraw must never run when new input survived the write');
  assert.ok(!saveNowBody.includes('applyMarkdownToDomRef.current?.(content);'),
    'the redraw must replay the current settled draft: after a newer reload adoption the stale snapshot would clobber the editor body');
  // 投影补漏：turndown 就绪回调把 DOM-only 编辑投影成草稿后也要登记。
  const loadTurndown = editor.indexOf('const loadTurndown = useCallback');
  const loadBody = editor.slice(loadTurndown, editor.indexOf('}, []);', loadTurndown));
  assert.match(
    loadBody,
    /rememberMarkdownDraft\(artifactPathRef\.current, projected, lastSavedRef\.current\)/,
    'projected DOM-only edits are unsaved content and must be cached',
  );
  const handleInput = editor.indexOf('const handleInput = useCallback');
  const handleBody = editor.slice(handleInput, editor.indexOf('}, [', handleInput));
  assert.match(handleBody, /rememberMarkdownDraft\(artifact\?\.path, next, lastSavedRef\.current\)/,
    'keystrokes must refresh the cached draft with the disk baseline');
  assert.doesNotMatch(handleBody, /rememberMarkdownDraft\(artifact\?\.path, prev\)/,
    'the zero-width nudge is not real draft content and must not be cached');
});

test('the editor initializes the save baseline from the freshly read disk text', () => {
  // 恢复的未保存草稿必须保持「脏」：保存基线来自 initialSavedText（面板刚
  // 读出的磁盘内容），不是草稿本身；否则关闭检查会因基线==草稿误报已保存
  // （P2-3）。纯磁盘文本不进缓存，面板关闭期间的外部更新才不被旧记录盖掉。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(editor, /initialSavedText,/, 'the disk baseline prop must be accepted');
  const mount = editor.indexOf('useEffect(() => {\n    const text = initialText || \'\';');
  assert.ok(mount > 0, 'the remount effect must exist');
  const body = editor.slice(mount, editor.indexOf('}, [artifact?.path, applyMarkdownToDom]);', mount));
  assert.match(body, /const saved = typeof initialSavedText === 'string' \? initialSavedText : text;/,
    'the save baseline must come from the freshly read disk text');
  assert.match(body, /lastSavedRef\.current = saved;/);
  assert.match(body, /if \(text !== saved\) \{\s*\n\s*rememberMarkdownDraft\(artifact\?\.path, text, saved\);/,
    'only unsaved drafts enter the cache; clean disk text must not');
  // 修复波按 lint（no-negated-condition）把三元改写成正条件形态，真值表
  // 不变：text !== saved ⇔ !(text === saved)，保护意图（恢复的草稿必须
  // 呈现未保存，关闭兜底保存才真的落盘）不变。
  assert.match(body, /setSaveState\(text === saved \? 'idle' : 'dirty'\);/,
    'a restored draft must surface as dirty so close-flush really saves');
});

test('the panel prefers the cached unsaved draft for the editor initial text', () => {
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  assert.match(panel, /import \{ EditableMarkdownPreview \} from '\.\/EditableMarkdownPreview\.jsx';/);
  assert.match(panel, /import \{ peekRestorableMarkdownDraft \} from '\.\/markdown-draft-cache\.mjs';/,
    'the lookup must validate the draft against the current disk text');
  const mdBranch = panel.indexOf("if (pv.kind === 'md')");
  assert.ok(mdBranch > 0, 'the markdown preview branch must exist');
  const branchBody = panel.slice(mdBranch, panel.indexOf("if (pv.kind === 'html')", mdBranch));
  assert.match(branchBody, /const unsavedDraft = sel \? peekRestorableMarkdownDraft\(sel\.path, pv\.text \|\| ''\) : undefined;/,
    'the panel must reconcile the cached draft with the freshly read disk text');
  assert.match(branchBody, /const mdInitialText = unsavedDraft \?\? \(pv\.text \|\| ''\);/,
    'the unsaved draft must win over the disk text on remount (?? keeps an emptied draft)');
  assert.match(branchBody, /initialText=\{mdInitialText\}/,
    'the editor initial text must come from the draft-aware value');
  assert.match(branchBody, /initialSavedText=\{pv\.text \|\| ''\}/,
    'the editor must receive the disk text as the save baseline');
});

test('the fullscreen preview keeps an in-place download action', () => {
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  const header = panel.indexOf('{/* header + tabs */}');
  assert.ok(header > 0, 'the header block must exist');
  const body = panel.slice(header, panel.indexOf('{/* body */}', header));
  // 可用性口径与侧栏 meta footer 同源:平台支持下载(Web 能力位/桌面恒可)。
  assert.match(panel, /const downloadSupported = !isWeb \|\| canDownloadArtifacts;/,
    'the platform gate must match the sidebar footer condition');
  assert.match(panel, /const fullscreenDownloadReady = isFullscreen && tab === 'preview' && sel && downloadSupported;/,
    'the action is offered only in the fullscreen preview of a selected artifact');
  assert.match(body, /\{fullscreenDownloadReady && \(/);
  assert.match(body, /data-testid="artifact-fullscreen-download"/);
  assert.match(body, /openArtifactExternal\(sel\.path, sel\.sessionId\)/,
    'the action must reuse the same open/download channel as the sidebar footer');
});

// ── 2026-11-28 评审：切换产物后，在途重读/保存结果不得投给当前预览（P2-①）──

test('reload and save results commit only against the live editor session and exact selection', () => {
  // 2026-11-28 评审 P2-① 第三轮：提交点必须核对「稳定的编辑器身份」与
  // 「选中文件身份」两把钥匙。旧实现按 ref 对象判断实例——useImperativeHandle
  // 在依赖变化时重建句柄（面板每次渲染都换 onSaved/onReloaded → saveNow →
  // 句柄），读取等待窗口内的普通重渲染就会把同一编辑器误判成新实例，首次
  // 失败横幅与重试入口被误丢；归属核对又只按归一化路径——同文件重开后的
  // 旧编辑器迟到回调仍被当成当前结果（改正文、mtime、清当前横幅），大小写
  // 敏感文件系统上仅大小写不同的两份文件也互相认账。
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  assert.match(panel, /import \{ isOwnedByCurrentEditor \} from '\.\/markdown-callback-ownership\.mjs';/,
    'the ownership verdict must be the shared session+exact-path helper');
  // 修复波按 react-hooks/refs 规则在两条语句之间插入 eslint-disable 说明行；
  // 放宽为允许夹注释行，钉的仍是「最新选择进 ref、供等待后核对」这一事实。
  assert.match(panel, /const selRef = useRef\(sel\);\s*\n(?:\s*\/\/[^\n]*\n)*\s*selRef\.current = sel;/,
    'the current selection must be tracked in a ref for post-await verification');
  assert.match(panel, /const mdEditorSessionRef = useRef\(1\);/,
    'the panel must own a stable editor-session counter');
  // preview() 装载预览即开新会话（编辑器随 loading 重挂）：同文件重开与
  // 换文件都换会话号，旧会话的在途回调据此整体作废。
  const previewAt = panel.indexOf('async function preview(a, options = {})');
  assert.ok(previewAt > 0, 'preview() must exist');
  const previewBody = panel.slice(previewAt, panel.indexOf('setExternalUpdateBlocked(false);', previewAt));
  assert.match(previewBody, /mdEditorSessionRef\.current \+= 1;/,
    'every preview load must open a new editor session');
  assert.ok(
    previewBody.includes('mdEditorSessionRef.current += 1;')
      && previewBody.indexOf('mdEditorSessionRef.current += 1;') < previewBody.indexOf('setPv({ loading: true });'),
    'the session must be opened before the remounting load starts',
  );
  // 保存/重读成功回调：会话 + 原始路径双钥匙核对，任何一把不符整体丢弃。
  assert.match(panel, /function updateMarkdownPreview\(text, info, forPath, forSession\)/,
    'the preview writer must know which session and file the callback came from');
  assert.match(
    panel,
    /if \(!isOwnedByCurrentEditor\(\{ callbackSession: forSession, liveSession: mdEditorSessionRef\.current, callbackPath: forPath, livePath: selRef\.current\?\.path \}\)\) return;/,
    'the commit gate must check the session key and the exact path key',
  );
  // 2026-11-28 评审 P2-① 第四轮：发起时固定身份。旧写法在回调执行时才读
  // mdEditorSessionRef.current——等待元信息期间同路径重开（切换菜单重选
  // 当前项）会重挂编辑器并推进会话号，旧编辑器迟到的保存/重读结果执行时
  // 读到的已是新会话号，双钥匙核对自我认证通过，旧结果仍覆盖当前预览基线
  // 与元信息并清掉读取失败/重试横幅。回调闭包必须携带发起时固定下来的
  // 会话号与路径；普通重渲染不改会话号，合法结果照常通过。
  const mdBranchAt = panel.indexOf("if (pv.kind === 'md')");
  const mdBranchEnd = panel.indexOf("if (pv.kind === 'html')", mdBranchAt);
  assert.ok(mdBranchAt > 0 && mdBranchEnd > mdBranchAt, 'the markdown preview branch must exist');
  const mdBranch = panel.slice(mdBranchAt, mdBranchEnd);
  assert.match(mdBranch, /const mdEditorPath = sel\.path;/,
    'the callback identity must fix the file path when the editor mounts');
  assert.match(mdBranch, /const mdEditorSession = mdEditorSessionRef\.current;/,
    'the callback identity must fix the editor session when the editor mounts');
  assert.match(mdBranch, /onSaved=\{\(text, info\) => updateMarkdownPreview\(text, info, mdEditorPath, mdEditorSession\)\}/,
    'the save callback must commit against the initiation identity');
  assert.match(mdBranch, /onReloaded=\{\(text, info\) => updateMarkdownPreview\(text, info, mdEditorPath, mdEditorSession\)\}/,
    'the reload callback must commit against the initiation identity');
  assert.doesNotMatch(panel, /updateMarkdownPreview\(text, info, sel\.path, mdEditorSessionRef\.current\)/,
    'reading the live session at execution time self-certifies a stale result after a same-file reopen');
  // artifactChange 观察者与就地重试：两个入口都要在提交前核对会话号与
  // 原始路径；ref 对象判据（每次渲染重建句柄）必须移除。
  const sessionGuards = panel.match(/mdEditorSessionRef\.current !== session/g) || [];
  assert.ok(sessionGuards.length >= 2,
    `watcher and retry must both verify the editor session: ${sessionGuards.length}`);
  const pathGuards = panel.match(/selRef\.current\?\.path !== reloadedPath/g) || [];
  assert.ok(pathGuards.length >= 2,
    `watcher and retry must both verify the exact selection path: ${pathGuards.length}`);
  assert.doesNotMatch(panel, /mdPreviewRef\.current !== editor/,
    'the ref-object identity check misfires on ordinary re-renders and must be gone');
  // 重试以 force 重读：读取失败期间落地的未保存编辑只挡「应用」不挡
  // 「重试读取」——否则重试会被入口脏检查拒绝，读故障状态被冲突提示顶掉。
  assert.match(panel, /reloadFromDisk\(\{ force: true \}\)/,
    'the retry must force the read so a dirty draft does not mask the read failure');
});

test('the fullscreen toggle confirms the save settlement before remounting the panel', () => {
  // 2026-11-28 评审 P2-② 第三轮：布局切换是双实例条件渲染，切换即卸载
  // 重挂面板与编辑器。旧实例的在途保存若拖到新实例装载、用户续写之后才
  // 结算，会按路径清掉缓存里的新稿；新稿保存失败后再次切换就会彻底丢失。
  // 切换必须先走 flush 的落定口径（写入确成且草稿已落定，含转换器未就绪
  // 的未投影编辑区输入），未落定不交出控制权。
  const panel = readSource('src', 'features', 'artifacts', 'ArtifactsPanel.jsx');
  assert.match(panel, /async function handleToggleFullscreen\(\)/,
    'the toggle must be an async handler so the flush can be awaited');
  const toggleAt = panel.indexOf('async function handleToggleFullscreen()');
  const toggleEnd = panel.indexOf('onToggleFullscreen?.();', toggleAt);
  assert.ok(toggleEnd > toggleAt, 'the handler must hand off only after the flush');
  const toggleBody = panel.slice(toggleAt, toggleEnd + 'onToggleFullscreen?.();'.length);
  assert.match(toggleBody, /const ok = await flushMarkdownPreview\(\);/,
    'the toggle must confirm the flush settlement first');
  assert.match(toggleBody, /if \(!ok\) return;/,
    'an unsettled draft must keep the editor open instead of remounting');
  assert.match(panel, /onClick=\{handleToggleFullscreen\}/,
    'the toggle button must go through the confirmed handler');
  assert.doesNotMatch(panel, /onClick=\{onToggleFullscreen\}/,
    'the direct hand-off must be gone');
});

test('a late settlement from an unmounted editor cannot clear the path-keyed draft cache', () => {
  // 2026-11-28 评审 P2-② 第三轮：旧编辑器的保存结算只比较自己的草稿，随
  // 后按路径清缓存——卸载兜底保存或在途保存若在新实例续写之后结算，新稿
  // 被一并清掉。清退必须以「本编辑器仍是挂载中的活动实例」为前提；卸载后
  // 的迟到结算跳过清退没有副作用，过期记录由 peek 的基线对账自会淘汰。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  assert.match(editor, /const editorMountedRef = useRef\(true\);/,
    'the editor must track whether it is still the mounted instance');
  assert.match(editor, /editorMountedRef\.current = false;/,
    'unmount must retire the instance');
  assert.match(
    editor,
    /import \{ isMarkdownFlushSettled, mayDiscardMarkdownDraft, settleMarkdownSaveOutcome \} from '\.\/markdown-save-confirmation\.mjs';/,
    'the discard licence must come from the shared save-confirmation module',
  );
  const saveNowAt = editor.indexOf('const saveNow = useCallback');
  const saveBody = editor.slice(saveNowAt, editor.indexOf('}, [artifact?.path', saveNowAt));
  assert.match(
    saveBody,
    /if \(mayDiscardMarkdownDraft\(\{\s*draftSettled: plan\.draftSettled,\s*editorMounted: editorMountedRef\.current\s*\}\)\) \{\s*discardMarkdownDraft\(artifact\?\.path\);/,
    'the cache discard must be licensed by both the settlement and the mounted state',
  );
});

test('the save settlement yields panel delivery and cache rebase to a newer reload (round 6)', () => {
  // 2026-11-28 评审 第六轮 P2：旧保存收尾会撤销同一 Markdown 较新重读的
  // 状态。写入确认推进保存版本之后、保存侧元信息返回之前，同文件的外部
  // 更新可以先完成重读：成功采用（编辑器基线与面板已随新磁盘内容更新）
  // 或读取故障（面板呈现重试入口）。收尾必须在写入确认点固定「已知悉的
  // 重读进度」，结算时比对——写入确认以来启动过重读就不得回填面板、不
  // 得按过期快照续记缓存基线；重绘以当前落定草稿为对象（新重读采用内容
  // 后旧快照重绘会把编辑区正文拨回旧保存结果）。
  const editor = readSource('src', 'features', 'artifacts', 'EditableMarkdownPreview.jsx');
  const saveNowAt = editor.indexOf('const saveNow = useCallback');
  const saveBody = editor.slice(saveNowAt, editor.indexOf('}, [artifact?.path', saveNowAt));
  const writeAt = saveBody.indexOf('await bridge.artifacts.writeArtifactText(artifact.path, content);');
  const genAt = saveBody.indexOf('const reloadGenAtWrite = reloadGenerationRef.current;');
  const infoAt = saveBody.indexOf('await bridge.artifacts.artifactInfo(artifact.path);');
  const planAt = saveBody.indexOf('const plan = settleMarkdownSaveOutcome({');
  assert.ok(writeAt > 0, 'the write must be awaited');
  assert.ok(genAt > writeAt, 'the known reload progress must be fixed at write confirmation');
  assert.ok(genAt < infoAt,
    'the snapshot must precede the metadata await: reloads starting during the wait are exactly the ones to detect');
  assert.ok(planAt > infoAt, 'the settlement must run after the metadata await returns');
  assert.match(saveBody, /reloadedSinceWrite: reloadGenerationRef\.current !== reloadGenAtWrite,/,
    'the settlement must compare the live generation against the write-confirmation snapshot');
  const deliverGateAt = saveBody.indexOf('if (plan.deliverToPanel) {');
  const onSavedAt = saveBody.indexOf('onSaved?.(content, info);');
  assert.ok(deliverGateAt > planAt, 'the panel delivery must be gated by the settlement verdict');
  assert.ok(onSavedAt > deliverGateAt,
    'onSaved must run only behind the delivery gate: an unconditional delivery reverts the panel to the stale save and clears the read-failed retry entry');
  const rebaseGateAt = saveBody.indexOf('} else if (plan.rebaseDraft) {');
  assert.ok(rebaseGateAt > 0, 'the cache rebase must stay gated on the settlement verdict');
});
