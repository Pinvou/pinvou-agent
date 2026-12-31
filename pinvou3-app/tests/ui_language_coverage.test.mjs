import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dict } from './helpers/i18n-all.js'; // full three-language dict: browser entry lazy-loads via i18n.js, tests use the aggregate shim
import {
  applyConnectorFailure,
  connectorErrorCopy,
  connectorErrorCodeForStep,
  connectorFailure,
  connectorUiStep,
  errorCode,
} from '../src/features/tools/connector-ui-state.js';

const source = relative => readFileSync(new URL(`../src/${relative}`, import.meta.url), 'utf8');
// Shape pins must not match text inside comments: a guard commented out in
// the source would otherwise still satisfy every anchor. Round-23 should-fix
// 2 dropped full-line `//` comments (live-verified — commenting out the
// send-registry delete left this suite green); round-24 minor-1 closes the
// two remaining holes at this single strip point, both live-verified against
// that same delete: wrapping it in `/* … */`, and hiding it as a trailing
// `//` comment behind live code. Block-comment contents are blanked with
// newlines preserved (a multi-line comment cannot fuse its neighbours into
// an anchor match) and `//` comment tails are dropped per line. For POSITIVE
// pins over-stripping can only fail loudly, never satisfy one; the same does
// NOT hold for negative pins (round-26 minor M9): stripping inside a future
// string or template literal containing `/*` could silently satisfy a
// doesNotMatch anchor, so every negative pin below runs against the RAW
// text (a pattern absent in the raw text is absent in the strip too).
const stripComments = text => text
  .replace(/\/\*[\s\S]*?\*\//g, comment => comment.replace(/[^\n]/g, ''))
  .split('\n')
  .map(line => line.replace(/\/\/.*$/, ''))
  .join('\n');

// The remaining source-consumption pins in this file are i18n coverage only
// (which components consume which dictionary namespaces, plus zh-literal
// leakage). The AuxChatPanel async-state-machine pins that used to live here
// were replaced by executing controller tests in aux_chat_controller.test.mjs
// (round-30 B1), and the remaining JSX shape pins moved to
// aux_chat_panel_contract.test.mjs — this file is i18n-only again.
const auxChatPanel = stripComments(source('features/aux-chat/AuxChatPanel.jsx'));
const chat = stripComments(source('features/chat/ChatView.jsx'));
const conversation = stripComments(source('features/conversation/ConversationTimeline.jsx'));
const codex = stripComments(source('features/codex/CodexAcpView.jsx'));
// Raw twins for the negative pins (round-26 minor M9, see the stripComments
// header): doesNotMatch anchors must see comments and string contents too.
const chatRaw = source('features/chat/ChatView.jsx');
const conversationRaw = source('features/conversation/ConversationTimeline.jsx');

for (const language of ['zh', 'en', 'ja']) {
  assert.equal(typeof dict[language].uiScheduled.targetSession, 'string', `${language}: target-session label is required`);
  for (const section of [
    'uiRemote',
    'uiMonitor',
    'uiSettings',
    'uiSettingsDetail',
    'uiPetSettings',
    'uiScheduled',
    'uiChat',
    'uiChatExtra',
    'uiChatScenes',
    'uiChatWorkspace',
    'artifactPreview',
    'uiToolStore',
    'uiPet',
    'uiWebConnection',
    'uiConversation',
    'uiComputerUse',
    'uiHomeMode',
    'uiAttachments',
    'uiCodex',
    'uiCodexWorkspace',
    'uiAcpProviders',
    'uiProjects',
    'uiArtifacts',
    'uiToolDetails',
    'uiBuiltinPlugins',
    'uiAuxChat',
    'uiBuiltinFeatures',
    'uiSessionMention',
    'uiSessionMessage',
    'uiScheduledTaskTool',
  ]) {
    assert.ok(dict[language][section], `${language}.${section} must exist`);
  }
  // Round-8 minor 15: key-pins for the two messaging-critical builtin keys
  // that previously could be deleted from all three locales with the suite
  // green — the switch-off notice and the plugin-card write capability line.
  for (const language of ['en', 'zh', 'ja']) {
    assert.ok(
      dict[language].uiBuiltinFeatures.disabledNotice,
      `${language}.uiBuiltinFeatures.disabledNotice must exist`,
    );
    assert.ok(
      dict[language].uiBuiltinPlugins.dataAccess['sessions.write'],
      `${language}.uiBuiltinPlugins.dataAccess.sessions.write must exist`,
    );
    // Round-26 minor 14: the remaining declared scopes were unpinned —
    // deleting automations.* from all three locales stayed green and the
    // plugin card fell back to rendering the raw key. Driven from the
    // app-automations manifest's declared data_access, so a new scope
    // without localized copy turns red here too.
    for (const scope of JSON.parse(
      readFileSync(new URL('../resources/mcp-servers/app-automations/manifest.json', import.meta.url), 'utf8'),
    ).data_access ?? []) {
      assert.ok(
        dict[language].uiBuiltinPlugins.dataAccess[scope],
        `${language}.uiBuiltinPlugins.dataAccess.${scope} must exist (declared in the app-automations manifest)`,
      );
    }
  }
  // 2026-10-18 visual sweep pins. dictJa spreads dictEn, so the section loop
  // above cannot see ja-only gaps: a ja-missing top-level key silently falls
  // back to English at runtime — exactly how the knowledge embed chip leaked.
  // Pin the chip keys with their real ja strings, and keep the monitor
  // banner's raw-error interpolation retired.
  for (const language of ['zh', 'en', 'ja']) {
    assert.ok(dict[language].kbEmbedOn, `${language}.kbEmbedOn must exist`);
    assert.ok(dict[language].kbEmbedOff, `${language}.kbEmbedOff must exist`);
    assert.ok(dict[language].uiMonitor.readFailed, `${language}.uiMonitor.readFailed must exist`);
    assert.ok(
      !('readError' in dict[language].uiMonitor),
      `${language}.uiMonitor.readError must stay retired (raw error text must not reach user copy)`,
    );
  }
  assert.equal(dict.ja.kbEmbedOff, '意味検索未設定 · 全文検索のみ');
  assert.notEqual(
    dict.ja.kbEmbedOn,
    dict.en.kbEmbedOn,
    'ja kbEmbedOn must be translated, not the English fallback',
  );
  // All 23 uiAuxChat keys are pinned (round-14 minor-3: the list previously
  // covered 13, so sendingHint/bindingHint and the six quote* keys could be
  // deleted from every dictionary with the suite green — and quoteChipCount's
  // absence renders `undefined` at runtime; round-30 D5 added quoteDuplicate
  // for the exact-duplicate notice; M6 removed discardStuck with the stuck
  // family it described — the atomic reset cannot get stuck that way;
  // round-35 MAJOR-3: newTopicConfirmShort (the visible armed label, whose
  // absence would render `undefined` on the destructive confirm) joined the
  // list the round after it shipped — count and list now agree again).
  for (const key of [
    'openLabel', 'panelTitle', 'landingHint', 'emptyState', 'inputPlaceholder',
    'send', 'busyHint', 'bindingHint', 'sendingHint', 'newTopic', 'newTopicConfirm',
    'newTopicConfirmShort',
    'sendFailed', 'ensureFailed', 'discardFailed', 'close',
    'quoteAction', 'quoteChipCount', 'quoteRemove',
    'quoteLimitSingle', 'quoteLimitCount', 'quoteLimitTotal', 'quoteDuplicate',
  ]) {
    assert.ok(dict[language].uiAuxChat[key], `${language}.uiAuxChat.${key} must exist`);
  }
  // Count guard (round-36 minor 9): the pin above lists 23 keys but cannot
  // see additions — a 24th key added to all three dictionaries passes the
  // existence loop silently and drifts the parity surface. Any key change
  // must update this count with the list in the same commit.
  assert.equal(
    Object.keys(dict[language].uiAuxChat).length,
    23,
    `${language}.uiAuxChat must hold exactly the 23 pinned keys`,
  );
  assert.ok(dict[language].uiSettings.providers, `${language}.uiSettings.providers must exist`);
  for (const key of [
    'addProvider', 'switch', 'official', 'current', 'export', 'import',
    'envConflictTitle', 'uninstallTitle', 'sessionProvider', 'faultManage',
    'thirdPartyWarning', 'deleteTitle', 'secretSet', 'notEnabled', 'restoreOfficial',
    'login', 'logout', 'loginWaiting', 'openLoginUrl', 'loginCodePlaceholder', 'submitCode', 'logoutRelayDisabled',
    'cancelInstall', 'installCancelled',
    'modelSlotsTitle', 'modelSlotsHint', 'modelSlotsRequired',
    // Dynamically-built keys invisible to static scans; these assertions are
    // the deletion guard for all three families:
    // - `copy[`slot_${slot}`]` in ProviderFormModal (CLAUDE_MODEL_SLOT_IDS),
    // - `copy[`agent${Cap(key)}`]` in ProvidersSection (agent registry keys),
    'slot_opus', 'slot_sonnet', 'slot_haiku', 'slot_fable', 'slot_subagent',
    'agentClaude', 'agentCodex', 'agentKimi',
    'contextWindow', 'contextWindowHint', 'contextWindowInvalid',
  ]) {
    assert.ok(dict[language].uiAcpProviders[key], `${language}.uiAcpProviders.${key} must exist`);
  }
  // - `t[`dep_${dep.key}`]` / `t[`depHint_${dep.hint}`]` in SettingsView, with
  //   the key values supplied at runtime by the Rust `checkDependencies`
  //   probes (top-level dict entries).
  for (const key of [
    'dep_pdf', 'dep_office_modern', 'dep_office_legacy', 'dep_ocr', 'dep_archive',
    'dep_email', 'dep_voice_asr', 'dep_voice_asr_model', 'dep_knowledge_embedding_model',
    'depHint_email_manual',
  ]) {
    assert.ok(dict[language][key], `${language}.${key} must exist`);
  }
  assert.ok(dict[language].uiScheduled.createFromTemplate, `${language}.uiScheduled.createFromTemplate must exist`);
  assert.ok(dict[language].uiScheduled.runHistory, `${language}.uiScheduled.runHistory must exist`);
  assert.ok(dict[language].uiSettingsDetail.restartNow, `${language}.uiSettingsDetail.restartNow must exist`);
  assert.ok(dict[language].uiSettingsDetail.deleteModelTitle, `${language}.uiSettingsDetail.deleteModelTitle must exist`);
  assert.ok(dict[language].uiChat.asrDownloadTitle, `${language}.uiChat.asrDownloadTitle must exist`);
  assert.ok(dict[language].uiChat.memoryMeta.preference, `${language}.uiChat.memoryMeta.preference must exist`);
  assert.ok(dict[language].uiChat.sceneModes.personalWorkbench, `${language}.uiChat.sceneModes.personalWorkbench must exist`);
  assert.ok(dict[language].uiChat.sceneModes.documentWriting, `${language}.uiChat.sceneModes.documentWriting must exist`);
  assert.ok(dict[language].uiChat.sceneModes.poster, `${language}.uiChat.sceneModes.poster must exist`);
  assert.ok(dict[language].uiChat.sceneModes.dataVisualization, `${language}.uiChat.sceneModes.dataVisualization must exist`);
  // The PPT scene returns via the #420 integration into the unified scene
  // cards, so the pptDesign label must exist again.
  assert.ok(dict[language].uiChat.sceneModes.pptDesign, `${language}.uiChat.sceneModes.pptDesign must exist`);
  // The sceneModes keys retired by the design-lane merge into work must
  // stay deleted.
  for (const deadKey of ['designGeneralPlaceholder']) {
    assert.equal(dict[language].uiChat.sceneModes[deadKey], undefined, `${language}.uiChat.sceneModes.${deadKey} is retired and must stay deleted`);
  }
  assert.ok(dict[language].uiChatView.placeholderSceneAdjust, `${language}.uiChatView.placeholderSceneAdjust must exist`);
  assert.ok(dict[language].uiChatView.placeholderSceneDataViz, `${language}.uiChatView.placeholderSceneDataViz must exist`);
  assert.ok(dict[language].uiChatView.placeholderScenePoster, `${language}.uiChatView.placeholderScenePoster must exist`);
  assert.ok(dict[language].uiChatView.placeholderScenePpt, `${language}.uiChatView.placeholderScenePpt must exist`);
  assert.ok(dict[language].uiChatView.placeholderPersonalWorkbench, `${language}.uiChatView.placeholderPersonalWorkbench must exist`);
  assert.ok(dict[language].uiChatScenes.pptDesign, `${language}.uiChatScenes.pptDesign must exist`);
  assert.equal(
    typeof dict[language].uiChat.sceneModes.clear,
    'function',
    `${language}.uiChat.sceneModes.clear must be a function`,
  );
  assert.ok(dict[language].uiChatExtra.draftingScheduled, `${language}.uiChatExtra.draftingScheduled must exist`);
  assert.ok(dict[language].uiSettingsDetail.settingsLoadFailed, `${language}.uiSettingsDetail.settingsLoadFailed must exist`);
  for (const key of [
    'imageCapabilityTestResponseTimeout',
    'imageCapabilityTestResponseInterrupted',
    'imageCapabilityTestResponseTooLarge',
  ]) {
    assert.ok(dict[language].uiSettingsDetail[key], `${language}.uiSettingsDetail.${key} must exist`);
  }
  // uiMultiAgent 收缩为活键集（ADR-0006）：开关行 + 行内专家卡 + 只读面板。
  // 确认卡/审批链/台账时代的键已随旧入口退役，不再断言存在。
  const multiAgent = dict[language].uiMultiAgent;
  assert.equal(typeof multiAgent.drawerTitle, 'function', `${language}.uiMultiAgent.drawerTitle must be a function`);
  assert.equal(typeof multiAgent.coordinationRow, 'function', `${language}.uiMultiAgent.coordinationRow must be a function`);
  for (const key of ['agentsListSummary', 'childAgentCount', 'expandChildren', 'collapseChildren']) {
    assert.equal(typeof multiAgent[key], 'function', `${language}.uiMultiAgent.${key} must be a function`);
  }
  for (const role of ['scout', 'manager', 'builder', 'reviewer', 'general']) {
    assert.ok(multiAgent.roleCards[role], `${language}.uiMultiAgent.roleCards.${role} must exist`);
  }
  for (const key of ['toggleLabel', 'toggleHint', 'close', 'loadingTranscript', 'emptyTranscript', 'blockedTag', 'pendingTag', 'panelResize', 'panelResizeHint', 'agentsListTitle', 'agentsEmpty', 'backToAgents', 'spawnedAgentsRowHint', 'runningAgentsTitle', 'runningAgentsCollapse', 'runningAgentsExpand']) {
    assert.ok(multiAgent[key], `${language}.uiMultiAgent.${key} must exist`);
  }
  for (const fnKey of ['spawnedAgentsRow', 'runningAgentsCount']) {
    assert.equal(typeof multiAgent[fnKey], 'function', `${language}.uiMultiAgent.${fnKey} must be a function`);
  }
  for (const cardKey of ['working', 'completed', 'failed', 'spawnFailed', 'interrupted', 'cancelled']) {
    assert.ok(multiAgent.agentCard[cardKey], `${language}.uiMultiAgent.agentCard.${cardKey} must exist`);
  }
  // The ConversationTimeline status badge renders uiConversation.cancelled for
  // the ledger's lowercase cancelled token (case-insensitive match); the key
  // must exist in all three locales.
  assert.ok(dict[language].uiConversation.cancelled, `${language}.uiConversation.cancelled must exist`);
  // Session mention (PR #586): every key consumed by SessionMentionControls /
  // ChatView must exist in all three locales (function keys typed as such).
  for (const key of ['menuTitle', 'menuEmpty', 'dropHint', 'cardUnavailable', 'cardDisabled', 'disabledNotice']) {
    assert.ok(dict[language].uiSessionMention[key], `${language}.uiSessionMention.${key} must exist`);
  }
  for (const fnKey of ['chipRemove', 'cardJump']) {
    assert.equal(typeof dict[language].uiSessionMention[fnKey], 'function', `${language}.uiSessionMention.${fnKey} must be a function`);
  }
  // uiSessionMessage (delivered-message sender card copy): every key must
  // exist and the fn-shaped entries must be functions — a drifted key
  // crashes UserBubble's copy.from call for every delivered message
  // (round-4 C1). Round-18 minor 20: this loop used to sit nested inside
  // the chipRemove/cardJump loop above, asserting every key twice.
  for (const key of ['fromUnknown', 'jump', 'unavailable']) {
    assert.ok(dict[language].uiSessionMessage[key], `${language}.uiSessionMessage.${key} must exist`);
  }
  for (const fnKey of ['from', 'jump']) {
    // Round-19 minor 18: `jump` is fn-shaped — a string drift crashes the
    // card render for every attributed delivery with the suite green (the
    // sibling section pins both its fns; this one only truthy-pinned `jump`).
    assert.equal(typeof dict[language].uiSessionMessage[fnKey], 'function', `${language}.uiSessionMessage.${fnKey} must be a function`);
  }
  // Count guard (round-15 m4): ja replaces the whole section object, so a
  // ja-missing key renders undefined rather than falling back — pin the
  // exact parity surface (8 keys, same set in all three locales).
  assert.equal(
    Object.keys(dict[language].uiSessionMention).length,
    8,
    `${language}.uiSessionMention must hold exactly the 8 pinned keys`,
  );
  assert.deepEqual(
    [...Object.keys(dict[language].uiSessionMention)].sort((a, b) => a.localeCompare(b)),
    ['cardDisabled', 'cardJump', 'cardUnavailable', 'chipRemove', 'disabledNotice', 'dropHint', 'menuEmpty', 'menuTitle'],
    `${language}.uiSessionMention must be the same key set in every locale`,
  );
  for (const deadKey of ['confirmTitle', 'impactLabels', 'startDenied', 'stages', 'terminal', 'workerCount', 'advancedEdit', 'planCompileError']) {
    assert.equal(multiAgent[deadKey], undefined, `${language}.uiMultiAgent.${deadKey} is retired and must stay deleted`);
  }
  // Round-24 minor 9: every uiScheduledTaskTool key pinned like the
  // uiSessionMention block — the section previously had only the
  // directional existence check, so a zh-only key deletion stayed green
  // (the exact drift class this coverage file exists to catch).
  for (const key of ['listLabel', 'duplicateNote', 'created', 'updated', 'deleted', 'deletedNote', 'pending', 'promptLabel', 'mismatchNote', 'updatedName']) {
    assert.ok(dict[language].uiScheduledTaskTool[key], `${language}.uiScheduledTaskTool.${key} must exist`);
  }
  for (const fnKey of ['limitSuffix', 'nameQuote']) {
    assert.equal(typeof dict[language].uiScheduledTaskTool[fnKey], 'function', `${language}.uiScheduledTaskTool.${fnKey} must be a function`);
  }
  assert.equal(
    Object.keys(dict[language].uiScheduledTaskTool).length,
    12,
    `${language}.uiScheduledTaskTool must hold exactly the 12 pinned keys`,
  );
  assert.deepEqual(
    [...Object.keys(dict[language].uiScheduledTaskTool)].sort((a, b) => a.localeCompare(b)),
    ['created', 'deleted', 'deletedNote', 'duplicateNote', 'limitSuffix', 'listLabel', 'mismatchNote', 'nameQuote', 'pending', 'promptLabel', 'updated', 'updatedName'],
    `${language}.uiScheduledTaskTool must be the same key set in every locale`,
  );
  // agentCard spawning-era keys: 'spawning' died with the inline expert card
  // (the aggregate count row only speaks in past-tense totals).
  assert.equal(multiAgent.agentCard.spawning, undefined, `${language}.uiMultiAgent.agentCard.spawning is retired and must stay deleted`);
  // The bottom-right code-style toggle was replaced by the All/Code pill in
  // the task list header; its tooltip copy must not come back as dead keys.
  for (const deadKey of ['sidebarCodeStyleOn', 'sidebarCodeStyleOff']) {
    assert.equal(dict[language][deadKey], undefined, `${language}.${deadKey} is retired and must stay deleted`);
  }
  // The vendor-residue sweep retired the intranet tool-store copy and the
  // MegaCube sidebar entry (no renderer consumes them and no tool data sets
  // tool.internal); the keys must not come back.
  for (const deadKey of ['internal', 'internalTitle', 'internalDesc', 'internalTools', 'internalCount', 'internalDirect']) {
    assert.equal(dict[language].uiToolStore[deadKey], undefined, `${language}.uiToolStore.${deadKey} is retired and must stay deleted`);
  }
  assert.equal(dict[language].megacubeSite, undefined, `${language}.megacubeSite is retired and must stay deleted`);
}

// 三语 key parity:zh 是全集基准,en 必须覆盖 zh 的每个叶子 key(ja 经 en
// spread 兜底,同样断言)。en/ja 历史上比 zh 多出的 settings 相关键属基线
// 固有(zh 侧由 UI 层默认值兜底),故只断言方向性覆盖而非严格相等——漏 key
// 的 en 用户会渲染 undefined,ja 也随 en 一起漏。
{
  const leafPaths = (obj, prefix = '') => {
    const out = [];
    for (const key of Object.keys(obj)) {
      const value = obj[key];
      const path = prefix ? `${prefix}.${key}` : key;
      if (value && typeof value === 'object' && !Array.isArray(value)) out.push(...leafPaths(value, path));
      else out.push(path);
    }
    return out;
  };
  const zhKeys = leafPaths(dict.zh);
  assert.ok(zhKeys.length > 2000, `zh leaf key count looks wrong: ${zhKeys.length}`);
  for (const language of ['en', 'ja']) {
    const known = new Set(leafPaths(dict[language]));
    const missing = zhKeys.filter((key) => !known.has(key));
    assert.deepEqual(
      missing,
      [],
      `${language} dictionary misses zh keys (renders undefined): ${missing.slice(0, 10).join(', ')}`,
    );
  }
  // 存在性断言挡不住「key 在、文案为空串」——archiveConfirmDetail 正是这
  // 个形状（key 三语齐全，zh 值为 ''，确认框静默少一行说明）。钉住：凡 en
  // 孪生带实质文案（非空白字符串或参数化函数）的叶子，zh/ja 侧必须同为带
  // 实质文案——空串、null、数字都会渲染成空行（round-8 审查补钉：原实现
  // 的 typeof==='string' 判定放过 null 值逃逸；今天三语叶子类型全库一致
  // ——字符串对字符串、函数对函数——该收紧零误报）。反向同样钉住：en
  // 空白而 zh/ja 带文案会重新武装同一腐烂形状（今天全库无此 key，一并入
  // 钉防回潮）。
  const carriesCopy = (value) => (typeof value === 'string' && !!value.trim()) || typeof value === 'function';
  const blankCopies = [];
  for (const language of ['zh', 'ja']) {
    for (const key of zhKeys) {
      const value = key.split('.').reduce((node, part) => (node == null ? node : node[part]), dict[language]);
      const enValue = key.split('.').reduce((node, part) => (node == null ? node : node[part]), dict.en);
      if (carriesCopy(enValue) && !carriesCopy(value)) {
        blankCopies.push(`${language}:${key}`);
      }
    }
  }
  for (const key of zhKeys) {
    const enValue = key.split('.').reduce((node, part) => (node == null ? node : node[part]), dict.en);
    if (carriesCopy(enValue)) continue;
    const localized = ['zh', 'ja'].some((language) => {
      const value = key.split('.').reduce((node, part) => (node == null ? node : node[part]), dict[language]);
      return carriesCopy(value);
    });
    if (localized) blankCopies.push(`en:${key}`);
  }
  assert.deepEqual(
    blankCopies,
    [],
    `copy presence diverges across locales (silent missing line): ${blankCopies.slice(0, 10).join(', ')}`,
  );
}

// Connector card desc overlay parity (wecom): localizeTool spreads the
// uiToolDetails entry over the tsToolsData baseline, so an overlay desc that
// trails a baseline capability bump silently hides the new capability in that
// language (the 1.3.4 pack bump added 制作演示文稿 to the baseline and its
// BUILTIN_CLI_BUNDLES mirror but missed all three overlays). The zh overlay is
// the same-language twin of the baseline and must stay identical to it; en/ja
// re-word, so their shipped capabilities are pinned by the rendered term
// instead. Intentionally condensed siblings (tmeet, ima) are exempt — they
// never claimed baseline equality.
{
  const baseline = source('features/tools/tool-common.jsx').match(/backendId: 'wecom', wecomCli: true,.*?desc: '([^']+)'/);
  assert.ok(baseline, 'tsToolsData must carry the wecom card desc');
  assert.equal(
    dict.zh.uiToolDetails.tools.wecom.desc,
    baseline[1],
    'the zh wecom overlay desc must stay identical to the tsToolsData baseline it overrides at render time',
  );
  assert.match(
    dict.en.uiToolDetails.tools.wecom.desc,
    /presentations/,
    'the en wecom overlay desc must keep presenting the presentations capability',
  );
  assert.match(
    dict.ja.uiToolDetails.tools.wecom.desc,
    /プレゼンテーション/,
    'the ja wecom overlay desc must keep presenting the presentations capability',
  );
}

// uiComputerUse (round-17): type parity across languages — a template
// flattened to a string in any language makes describeConfirmAction's
// function guard fall back to the raw English summary while the generic
// leaf walk above stays green. Also pin that the consent surface and the
// settings section actually consume the namespace.
{
  const typedLeafKeys = (obj, prefix = '') => {
    const out = [];
    for (const key of Object.keys(obj)) {
      const value = obj[key];
      const path = prefix ? `${prefix}.${key}` : key;
      if (value && typeof value === 'object' && !Array.isArray(value)) out.push(...typedLeafKeys(value, path));
      else out.push([path, typeof value]);
    }
    return out;
  };
  const zhTypes = new Map(typedLeafKeys(dict.zh.uiComputerUse));
  // Count guard (R8: this section previously had only a `>= 37` lower
  // bound, so deleting a key from all three dictionaries at once — or from
  // zh alone, breaking parity — passed the whole suite). Any key change
  // must update this count in the same commit; the section currently holds
  // 68 leaves including the three platform consent caveats (mac/linux/
  // windows), the unknown-platform honesty line (R16 adds its settings-note
  // twin, `virtualNoteUnknownPlatform`), and the R12 pair (the
  // live-physical fact reworded + the new gated future-isolation promise).
  assert.equal(zhTypes.size, 68, `uiComputerUse must hold exactly the 68 pinned leaves (found ${zhTypes.size})`);
  for (const language of ['en', 'ja']) {
    const types = new Map(typedLeafKeys(dict[language].uiComputerUse));
    assert.equal(
      types.size,
      zhTypes.size,
      `${language}.uiComputerUse must hold exactly as many leaves as zh`,
    );
    for (const [key, type] of zhTypes) {
      assert.ok(types.has(key), `${language}.uiComputerUse.${key} must exist (parity with zh)`);
      assert.equal(types.get(key), type, `${language}.uiComputerUse.${key} must be a ${type} like zh`);
    }
  }
  // The platform consent caveats are the honest-isolation surface: each
  // must exist in every language or the grant dialog silently renders no
  // caveat for that platform. The unknown-platform honesty line also gets
  // a content anchor (R14): presence-only typing let a single-language
  // drop to empty/placeholder text pass the whole suite.
  for (const key of ['grantMacCaveat', 'grantLinuxCaveat', 'grantWindowsCaveat', 'grantUnknownPlatformCaveat', 'virtualNoteUnknownPlatform']) {
    for (const language of ['zh', 'en', 'ja']) {
      assert.equal(
        typeof dict[language].uiComputerUse[key],
        'string',
        `${language}.uiComputerUse.${key} must be a string`,
      );
    }
  }
  const unknownPlatformAnchors = ['isolation', '分離', '隔离'];
  for (const [index, language] of ['en', 'ja', 'zh'].entries()) {
    const line = dict[language].uiComputerUse.grantUnknownPlatformCaveat;
    assert.ok(
      line.length > 20 && line.includes(unknownPlatformAnchors[index]),
      `${language}.grantUnknownPlatformCaveat must carry the real honesty line \
       (anchor "${unknownPlatformAnchors[index]}", got ${JSON.stringify(line)})`,
    );
  }
  // R16: the settings-note twin of the honesty line — the settings row
  // renders it when the platform capability is absent, so the absolute
  // "never shows on your screen" hint never stands on the page unqualified.
  const settingsUnknownAnchors = ['could not be verified', '検証できなかった', '无法验证'];
  for (const [index, language] of ['en', 'ja', 'zh'].entries()) {
    const line = dict[language].uiComputerUse.virtualNoteUnknownPlatform;
    assert.ok(
      line.length > 20 && line.includes(settingsUnknownAnchors[index]),
      `${language}.uiComputerUse.virtualNoteUnknownPlatform must carry the \
       honesty line (anchor "${settingsUnknownAnchors[index]}", got ${JSON.stringify(line)})`,
    );
  }
  // The per-OS disclosure is maintained TWICE per platform (settings note +
  // grant caveat) and must not drift apart: both copies of a platform's
  // residual share anchor phrases in every language (R9: nothing compared
  // the two copies before).
  const disclosureAnchors = [
    ['virtualNoteMacos', 'grantMacCaveat', ['best-effort', 'できる限り', '尽力']],
    // R12 (M2): the R11 en settings note silently dropped the
    // session-scope rearrangement disclosure the ja/zh notes carry — the
    // single generic anchor above could not see it. Anchor the
    // rearrangement + overlap-free-verification sentences specifically.
    ['virtualNoteMacos', 'grantMacCaveat', ['top-left corner', '画面の左上へ', '屏幕左上角']],
    // R14: the remaining consent-critical sentences get their own anchors —
    // a single-language drop of any of them passed the suite before (the
    // exact-leaf count cannot see content, only keys).
    ['virtualNoteMacos', 'grantMacCaveat', ['keep running', 'し続け', '继续运行']],
    ['virtualNoteMacos', 'grantMacCaveat', ['mirror set', 'ミラーセット', '镜像集合']],
    // R15: the macOS clipboard channel is consent-critical (the R9 Windows
    // precedent) and the pre-consent construction ordering is the honest
    // framing for the placement sentence — both disclosures exist in both
    // keys of the mac pair in every language, anchored so a single-language
    // drop fails the suite.
    ['virtualNoteMacos', 'grantMacCaveat', ['clipboard', 'クリップボード', '剪贴板']],
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['even if you deny', 'この要求を拒否した場合でも', '即使你拒绝'],
    ],
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['without the Accessibility permission', 'アクセシビリティ権限がない', '未授予辅助功能权限'],
    ],
    // R16: the macOS Stop-does-not-close + wedged-press truths reach the
    // user-facing pair too (they used to live only in the model-facing
    // target note) — anchored so a single-language drop fails the suite.
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['Pressing Stop does not close', '停止を押しても', '按下“停止”不会关闭'],
    ],
    // R17: the wedged-press clause is a SEPARATE sentence in the same
    // pair — the Stop anchor above still matched with the clause dropped
    // (in one language or all), so the clause gets its own row. Same for
    // the overlap-free-verification sentence the R12 comment claimed was
    // anchored: only the top-left-corner anchor existed.
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['mid-gesture', '押されたまま', '保持按下'],
    ],
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['overlap-free', '重なり', '不重叠'],
    ],
    // The #919 follow-up scenario sentences are consent-critical too (the
    // mirroring prompt decides virtual-vs-mirrored, the identity pool caps
    // concurrency, and the refused-start recovery is the only path after a
    // refusal): anchor each so a single-language drop fails the suite.
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['Screen Mirroring prompt', '画面をミラーリング」の確認', '屏幕镜像」询问'],
    ],
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['pool of at most four', '（最大 4 つ）のプール', '身份池'],
    ],
    [
      'virtualNoteMacos',
      'grantMacCaveat',
      ['a refused start recovers', '開始が拒否された場合', '启动被拒绝时'],
    ],
    ['virtualNoteLinux', 'grantLinuxCaveat', ['raw Wayland', 'raw Wayland', 'raw Wayland']],
    // R18: the Linux wind-down abruptness (group SIGKILL at Stop, unsaved
    // work lost) reached the model-facing note in R15 but never the
    // user-facing pair — both sibling platforms carry their Stop semantics
    // here, so the Linux pair gets its own anchor.
    [
      'virtualNoteLinux',
      'grantLinuxCaveat',
      ['Pressing Stop ends', '「停止」を押すと', '按下“停止”会立即'],
    ],
    [
      'virtualNoteLinux',
      'grantLinuxCaveat',
      ['unsaved work in them is lost', '未保存の作業は失われ', '未保存的工作会丢失'],
    ],
    ['virtualNoteWindows', 'grantWindowsCaveat', ['broker', 'ブローカー', '系统中转']],
    ['virtualNoteWindows', 'grantWindowsCaveat', ['clipboard', 'クリップボード', '剪贴板']],
    [
      'virtualNoteWindows',
      'grantWindowsCaveat',
      ['session is fully closed', 'セッションを完全に閉じた', '会话完全关闭'],
    ],
    ['virtualNoteWindows', 'grantWindowsCaveat', ['Alt+Tab', 'Alt+Tab', 'Alt+Tab']],
    // (#897 review P2) the Windows stack winds down the agent-opened apps
    // at Stop/revoke (like Linux), so the user-facing pair must promise
    // the same kill-and-unsaved-work truth the Linux pair anchors above —
    // the old copy claimed Stop does not close the display's apps, which
    // matched only the broker-escaped and teardown-backstop survivors.
    [
      'virtualNoteWindows',
      'grantWindowsCaveat',
      ['ends the apps the agent opened there immediately', '直ちに終了します', '会立即结束助手在其中打开的应用'],
    ],
    [
      'virtualNoteWindows',
      'grantWindowsCaveat',
      ['unsaved work in them is lost', '保存されていない作業は失われ', '未保存的工作会丢失'],
    ],
  ];
  // (#897 review P2, two-phase survivor truth) ordinary children also
  // survive until session teardown — the exclusive only-broker clause must
  // not come back. Caveat-only (the note/caveat dual-surface scheme does
  // not apply): the sentence lives in the Stop consent copy.
  const survivorAnchors = [
    ['grantWindowsCaveat', 'child processes those apps spawned keep running until the session is fully closed', '派生した子プロセスはセッションを完全に閉じたときにのみ回収されます', '派生的子进程会继续运行、直到会话完全关闭'],
  ];
  for (const [key, enAnchor, jaAnchor, zhAnchor] of survivorAnchors) {
    assert.ok(
      dict.en.uiComputerUse[key].includes(enAnchor) &&
        dict.ja.uiComputerUse[key].includes(jaAnchor) &&
        dict.zh.uiComputerUse[key].includes(zhAnchor),
      `${key} must keep the two-phase survivor anchor in every locale`,
    );
  }
  for (const [noteKey, caveatKey, anchors] of disclosureAnchors) {
    for (const [index, language] of ['en', 'ja', 'zh'].entries()) {
      const anchor = anchors[index];
      const note = dict[language].uiComputerUse[noteKey];
      const caveat = dict[language].uiComputerUse[caveatKey];
      assert.ok(
        note.includes(anchor),
        `${language}.${noteKey} must keep the platform residual anchor "${anchor}"`,
      );
      assert.ok(
        caveat.includes(anchor),
        `${language}.${caveatKey} must keep the platform residual anchor "${anchor}"`,
      );
    }
  }
  // (#897 r9) The anchors above are positive-only: they cannot catch a
  // regression that RE-ADDS the superseded claim alongside the new truth.
  // The old Stop sentence's distinctive phrasing must stay gone from both
  // Windows surfaces in every locale.
  const supersededStopPhrases = [
    ['Pressing Stop does not close', 'Pressing Stop does not close the apps opened in the display'],
    ['「停止」を押しても', 'アプリは終了しません'],
    ['按“停止”不会结束', '停止并不会结束'],
  ];
  for (const [noteKey, caveatKey] of [['virtualNoteWindows', 'grantWindowsCaveat']]) {
    for (const [index, language] of ['en', 'ja', 'zh'].entries()) {
      const text = `${dict[language].uiComputerUse[noteKey]}\n${dict[language].uiComputerUse[caveatKey]}`;
      for (const phrase of supersededStopPhrases[index]) {
        assert.ok(
          !text.includes(phrase),
          `${language}.${noteKey}/${caveatKey} must not reintroduce the superseded Stop claim "${phrase}"`,
        );
      }
    }
  }
  // The virtual grant description's device-reach sentence (audio/camera) is
  // a single key (no note/caveat pair) — anchor it per language too (R14).
  const deviceReachAnchors = ['audio and camera', 'オーディオ/カメラ', '音频/摄像头'];
  for (const [index, language] of ['en', 'ja', 'zh'].entries()) {
    assert.ok(
      dict[language].uiComputerUse.grantDescVirtual.includes(deviceReachAnchors[index]),
      `${language}.grantDescVirtual must keep the audio/camera device-reach \
       anchor "${deviceReachAnchors[index]}"`,
    );
  }
  // R15: the remaining consent-critical sentences without a note/caveat
  // pair get their own single-key anchors — a single-language drop of any
  // of them passed the suite before (the exact-leaf count cannot see
  // content, only keys). The base isolation claim, the screening-inactivity
  // clause on the virtual grant, and the physical arm's best-effort
  // screening clause are all honesty-load-bearing.
  const singleKeyAnchors = [
    ['grantDescVirtual', 'never shows on your screen', 'あなたの画面には表示されない', '画面不会出现在你的屏幕上'],
    ['grantDescVirtual', 'a real UI tree', '実際の UI ツリー', '真实的 UI 树'],
    ['grantDesc', 'screening is best-effort', '確認はベストエフォートであり', '确认是尽力而为的'],
    // R17: the Screen Recording sharing sentence lives only in the macOS
    // settings note (no caveat twin), so it rides the single-key scheme.
    ['virtualNoteMacos', 'Screen Recording', '画面収録', '屏幕录制'],
  ];
  for (const [key, enAnchor, jaAnchor, zhAnchor] of singleKeyAnchors) {
    for (const [language, anchor] of [
      ['en', enAnchor],
      ['ja', jaAnchor],
      ['zh', zhAnchor],
    ]) {
      assert.ok(
        dict[language].uiComputerUse[key].includes(anchor),
        `${language}.uiComputerUse.${key} must keep the consent anchor "${anchor}"`,
      );
    }
  }
  assert.match(source('features/chat/ChatView.jsx'), /t\.uiComputerUse/);
  assert.match(source('features/settings/SettingsView.jsx'), /uiComputerUse/);
}

const main = source('app/main.jsx');
assert.match(main, /emit\(['"]ui:language_changed['"], \{ language: lang \}\)/);
const viewLoaders = source('app/view-loaders.js');
assert.match(viewLoaders, new RegExp("toolStore: \\(\\) => import\\('\\.\\./features/tools/ToolStoreView\\.jsx'\\)"));
assert.match(main, /<LazyToolStoreView[^>]*t=\{t\}/);
assert.match(main, /<WebConnectionStatus[^>]*t=\{t\}/);
assert.match(main, /<ViewErrorBoundary[^>]*heading=\{t\.uiSettingsDetail\.settingsLoadFailed\}[^>]*t=\{t\}/);
assert.match(viewLoaders, new RegExp("codex: \\(\\) => import\\('\\.\\./features/codex/CodexAcpView\\.jsx'\\)"));
// The main window renders codex through the LazyCodexAcpView wrapper (which
// internally consumes the same view-loaders chunk); its error fallback copy
// still flows through i18n.
assert.match(main, /<CodexAcpView[^>]*t=\{t\}/);
// The settings error boundary has been merged into the shared ViewErrorBoundary; its title flows through i18n via the heading prop.
const viewErrorBoundary = source('shared/ViewErrorBoundary.jsx');
assert.match(viewErrorBoundary, /this\.props\.heading \|\| copy\.viewLoadFailed/);
assert.doesNotMatch(viewErrorBoundary, />设置页加载失败</);

const petWindow = source('features/pet/PetWindow.jsx');
// The language follow (get_settings seed + ui:language_changed listener)
// lives in the shared hook since the FFE7-1 extraction; the pet window must
// still adopt it and the hook must keep both sides of the contract.
assert.match(petWindow, /useFollowMainWindowLanguage\(/);
const followHook = source('hooks/useFollowMainWindowLanguage.js');
assert.match(followHook, /invokeTauri\(['"]get_settings['"]\)/);
assert.match(followHook, /listen\(['"]ui:language_changed['"]/);
assert.match(petWindow, /const petCopy = t\.uiPet/);

assert.match(source('features/monitor/MonitorView.jsx'), /t\.uiMonitor/);
const scheduledTasks = source('features/scheduled/ScheduledTasksView.jsx');
assert.match(scheduledTasks, /const scheduledCopy = t\.uiScheduled/);
assert.match(scheduledTasks, /scheduledCopy\.taskName/);
assert.match(scheduledTasks, /scheduledCopy\.runHistory/);
assert.doesNotMatch(scheduledTasks, />立即运行</);
assert.match(source('features/tools/ToolStoreView.jsx'), /const storeCopy = t\.uiToolStore/);
assert.match(source('features/tools/ToolStoreView.jsx'), /localizeTool\(baseTool, t\)/);
const settings = source('features/settings/SettingsView.jsx');
assert.match(settings, /t\.uiSettings/);
assert.match(settings, /const settingsCopy = t\.uiSettingsDetail/);
assert.match(settings, /settingsCopy\.addSearch/);
assert.match(settings, /settingsCopy\.deleteModelTitle/);
assert.doesNotMatch(settings, />添加搜索源</);
assert.match(chat, /const chatCopy = t\.uiChat/);
assert.match(chat, /chatCopy\.asrDownloadTitle/);
assert.match(chat, /chatCopy\.memoryMeta/);
assert.match(chat, /chatCopy\.sceneModes/);
assert.match(chat, /chatViewCopy\.placeholderSceneAdjust/);
assert.match(chat, /chatViewCopy\.placeholderSceneDataViz/);
assert.match(chat, /chatViewCopy\.placeholderScenePoster/);
assert.doesNotMatch(chatRaw, /designGeneralPlaceholder/);
assert.doesNotMatch(chatRaw, /label:\s*'个人工作台'/);
assert.doesNotMatch(chatRaw, /label:\s*'公文写作'/);
assert.doesNotMatch(chatRaw, /label:\s*'数据可视化'/);
assert.doesNotMatch(chatRaw, /`取消\$\{scene\.label\}`/);
assert.doesNotMatch(chatRaw, /:\s*'描述你想生成或调整的内容'/);
assert.doesNotMatch(chatRaw, />下载语音识别模型</);
assert.match(auxChatPanel, /const copy = t\.uiAuxChat/);
assert.match(auxChatPanel, /copy=\{conversationCopy\}/);
assert.match(source('features/pet/PetSettingsSection.jsx'), /t\.uiPetSettings/);
assert.match(conversation, /conversationCopy\(copy\)/);
assert.doesNotMatch(conversationRaw, />等待授权</);
assert.match(codex, /const codexCopy = t\.uiCodex/);
assert.match(codex, /copy=\{t\.uiConversation\}/);
assert.match(codex, /copy=\{t\.uiCodexWorkspace\}/);
const workspace = source('features/codex/CodexWorkspacePanel.jsx');
assert.match(workspace, /\{copy\.title\}/);
assert.doesNotMatch(workspace, />工作区</);
const providersSection = source('features/settings/ProvidersSection.jsx');
assert.match(providersSection, /const copy = t\.uiAcpProviders/);
assert.doesNotMatch(providersSection, />新增 Provider</);
assert.doesNotMatch(providersSection, />切换</);
assert.doesNotMatch(providersSection, />官方登录</);
const settingsViewProviders = source('features/settings/SettingsView.jsx');
assert.match(settingsViewProviders, /t\.uiSettings\.providers/);
assert.match(settingsViewProviders, /<ProvidersSection/);
const providerFormModal = source('features/settings/ProviderFormModal.jsx');
assert.match(providerFormModal, /invokeTauri\(['"]save_acp_provider['"]/);
assert.doesNotMatch(providerFormModal, /placeholder=\{?['"]输入 API Key/);
const codexViewProviders = source('features/codex/CodexAcpView.jsx');
assert.match(codexViewProviders, /set_codex_acp_session_provider/);
assert.match(codexViewProviders, /t\.uiAcpProviders/);
const personas = source('features/personas/Personas.jsx');
assert.match(personas, /\{t\.cpMyCards\}/);
assert.doesNotMatch(personas, /ExpertTeamsPanel|expertPoolTeamTab|expertPoolIndividualTab/);

// 设计检查器字体预设:数据侧 label 保留中文原名(选中态比较键),展示走 labelKey;
// 每个预设都必须声明 labelKey 且三语词典都有该 key,否则 en/ja 用户会看到中文原名。
const fontPresets = source('features/artifacts/DesignInspectorPanel.jsx');
const fontLabelKeys = [...fontPresets.matchAll(/labelKey: '(\w+)'/g)].map(m => m[1]);
assert.ok(fontLabelKeys.length >= 9, `font presets should declare labelKey, found ${fontLabelKeys.length}`);
for (const language of ['zh', 'en', 'ja']) {
  for (const key of fontLabelKeys) {
    assert.ok(dict[language].uiArtifacts[key], `${language}.uiArtifacts.${key} must exist`);
  }
}

// 个人工作台模板 chip:每个模板 id 三语都要有展示名;数据侧 zh title 只是
// 草稿匹配与消息 meta 的正本,不直接展示给 en/ja 用户。
const workbench = source('features/chat/personal-workbench-scene.js');
const workbenchTemplateIds = [...workbench.matchAll(/\n {4}id: '([\w-]+)',/g)].map(m => m[1]);
assert.equal(workbenchTemplateIds.length, 7, `expected 7 workbench templates, found ${workbenchTemplateIds.length}`);
for (const language of ['zh', 'en', 'ja']) {
  for (const id of workbenchTemplateIds) {
    assert.ok(dict[language].uiChatScenes.workbenchTemplates[id], `${language}.uiChatScenes.workbenchTemplates.${id} must exist`);
  }
}

// Connector flow-card failures: stored as error codes and localized at render
// time, so en/ja users never see raw (often Chinese) backend text. The raw
// backend diagnostic is never rendered in the flow card (same border as the
// Official repo's PR #442: the localized category message is the only copy).
// cli_data_access_disabled is dingtalk's org-level CLI block: only an org
// admin can fix it, so the copy carries the remediation instead of the
// generic retry advice.
const connectorErrorCodes = ['runtime_prepare_failed', 'cli_install_failed', 'auth_start_failed', 'registration_failed', 'auth_failed', 'skills_enable_failed', 'cli_data_access_disabled', 'consent_persist_failed', 'connect_consent_persist_failed', 'unknown'];
for (const language of ['zh', 'en', 'ja']) {
  for (const code of connectorErrorCodes) {
    const copy = dict[language].uiToolStore.connectorErrors[code];
    assert.equal(typeof copy, 'string', `${language}.uiToolStore.connectorErrors.${code} must exist`);
    assert.ok(copy.length > 0, `${language}.uiToolStore.connectorErrors.${code} must not be empty`);
  }
  assert.ok(typeof dict[language].updateCheckFailed === 'string' && dict[language].updateCheckFailed.length > 0, `${language}.updateCheckFailed must exist and not be empty`);
  assert.ok(typeof dict[language].updateInstallFailed === 'string' && dict[language].updateInstallFailed.length > 0, `${language}.updateInstallFailed must exist and not be empty`);
  for (const retired of ['connFailed', 'dingtalkSkillsFailed', 'tmeetAuthIncomplete']) {
    assert.equal(dict[language].uiToolStore[retired], undefined, `${language}.uiToolStore.${retired} is replaced by connectorErrors`);
  }
  // Round-37 F1 (review #455): presence guards for the keys whose deletion
  // previously failed nothing — dropping one from a locale must fail now.
  for (const key of ['installedReady', 'welcomeOptInFailed']) {
    assert.equal(typeof dict[language].uiChat[key], 'string', `${language}.uiChat.${key} must exist and not be empty`);
    assert.ok(dict[language].uiChat[key].length > 0, `${language}.uiChat.${key} must not be empty`);
  }
  for (const key of ['switchedOffPacks', 'notAppliedPacks']) {
    assert.equal(typeof dict[language].uiChatScenes[key], 'function', `${language}.uiChatScenes.${key} must exist`);
  }
  assert.equal(
    typeof dict[language].uiToolStore.connectorErrors.consent_persist_failed,
    'string',
    `${language}.uiToolStore.connectorErrors.consent_persist_failed must exist and not be empty`
  );
  // feat/connector-connect-grants-enable: the connect channel's fail-closed twin.
  assert.equal(
    typeof dict[language].uiToolStore.connectorErrors.connect_consent_persist_failed,
    'string',
    `${language}.uiToolStore.connectorErrors.connect_consent_persist_failed must exist and not be empty`
  );
}
// The render lookup must resolve own keys only: `constructor`/`toString` pass the
// snake_case code pattern but would resolve to Object.prototype functions.
const connectorErrorsDict = dict.en.uiToolStore.connectorErrors;
assert.equal(connectorErrorCopy(connectorErrorsDict, 'auth_failed'), connectorErrorsDict.auth_failed);
assert.equal(connectorErrorCopy(connectorErrorsDict, 'constructor'), '');
assert.equal(connectorErrorCopy(connectorErrorsDict, 'toString'), '');
assert.equal(connectorErrorCopy(connectorErrorsDict, 'valueOf'), '');
assert.equal(connectorErrorCopy(connectorErrorsDict, 'hasOwnProperty'), '');
assert.equal(connectorErrorCopy(connectorErrorsDict, 42), '');
assert.equal(connectorErrorCopy(connectorErrorsDict, null), '');
assert.equal(connectorErrorCopy(null, 'auth_failed'), '');
assert.equal(errorCode({ code: 'auth_failed', message: 'raw diagnostic' }), 'auth_failed');
assert.equal(errorCode(new Error('cli_install_failed: raw backend detail')), 'cli_install_failed');
assert.equal(errorCode(new Error('raw backend detail')), '');
assert.equal(errorCode({ code: 'Not A Code' }), '');
assert.equal(errorCode(null), '');
assert.equal(errorCode(42), '');
assert.equal(errorCode(':leading-separator'), '');
assert.equal(connectorErrorCodeForStep('runtime'), 'runtime_prepare_failed');
assert.equal(connectorErrorCodeForStep('cli'), 'cli_install_failed');
assert.equal(connectorErrorCodeForStep('register'), 'registration_failed');
assert.equal(connectorErrorCodeForStep('qr'), 'auth_failed');
assert.equal(connectorErrorCodeForStep('bogus'), 'unknown');
assert.deepEqual(connectorFailure({ code: 'auth_failed', message: 'raw backend diagnostic' }, 'qr'), { errorCode: 'auth_failed' });
assert.deepEqual(connectorFailure(new Error('raw install diagnostic'), 'cli'), { errorCode: 'cli_install_failed' });
assert.equal(connectorUiStep({ active: 'cli' }, 'authorize'), 'qr');
assert.equal(connectorUiStep({ active: 'connect' }, 'register'), 'connect');
assert.equal(connectorUiStep({ active: 'qr' }, 'register'), 'qr');
assert.equal(connectorUiStep(null, 'register'), 'connect');
assert.equal(connectorUiStep({ active: 'cli' }), 'cli');
{
  const failed = applyConnectorFailure(
    { active: 'cli', steps: { runtime: 'done', cli: 'done' } },
    { code: 'auth_failed', message: 'raw backend diagnostic' },
    'authorize',
  );
  assert.equal(failed.phase, 'error');
  assert.equal(failed.errorCode, 'auth_failed');
  assert.equal(failed.steps.cli, 'done');
  assert.equal(failed.steps.qr, 'error');
  assert.equal(Object.hasOwn(failed.steps, 'authorize'), false);
  // The raw diagnostic must not be carried on the flow state at all.
  assert.equal(Object.hasOwn(failed, 'err'), false);
  assert.equal(Object.hasOwn(failed, 'detail'), false);
  assert.equal(Object.hasOwn(failed, 'errStep'), false);
}
{
  const toolStore = source('features/tools/ToolStoreView.jsx');
  // All four flow cards must receive the localized-code dictionary — one card
  // losing the prop would silently degrade that connector's failures to the
  // generic connectionIncomplete fallback.
  assert.ok(
    (toolStore.match(/errors=\{storeCopy\.connectorErrors\}/g) || []).length >= 4,
    'all four flow cards must receive the connectorErrors dictionary',
  );
  assert.match(toolStore, /connectorErrorCopy\(errors, flow\.errorCode\) \|\| errors\.unknown \|\| copy\.connectionIncomplete/);
  // The connected toast must read its copy through the latest ref at event
  // time, so a mid-flow language switch shows the toast in the new language
  // (the ref effect has no dep array and is declared before the listeners).
  assert.match(toolStore, /const toastCopyRef = useRef\(null\);/);
  assert.match(toolStore, /toastCopyRef\.current = \{ doneTitle, enabledSubtitle: detailCopy\.actions\.enabled \};/);
  assert.match(toolStore, /toastCopyRef\.current && toastCopyRef\.current\.doneTitle/);
  // The auto-collapse timer must only close a card that already reached
  // 'done': a stale timer from a previous round would destroy a freshly
  // re-opened card and strand the busy slot with it.
  assert.ok(
    (toolStore.match(/setTimeout\(\(\) => conn\.setFlow\(f => \(f && f\.phase === 'done' \? null : f\)\), 1800\)/g) || []).length >= 2,
    'both connected listeners must guard the auto-collapse against a re-opened card',
  );
  assert.match(toolStore, /applyConnectorFailure\(f, p, p\.phase\)/);
  assert.doesNotMatch(toolStore, /\berr:\s*String\(/);
  assert.doesNotMatch(toolStore, /flow\.err\b/);
  assert.doesNotMatch(toolStore, /flow\.detail\b/);
  assert.doesNotMatch(toolStore, /console\.error\([^\n]*connect failed:[^\n]*,\s*e\)/);
  const tauriSource = relative => readFileSync(new URL(`../src-tauri/src/${relative}`, import.meta.url), 'utf8');
  const feishu = tauriSource('features/connectors/feishu.rs');
  assert.match(feishu, /"phase": "register", "code": "registration_failed"/);
  assert.match(feishu, /"phase": "authorize", "code": "auth_failed"/);
  for (const connector of ['wecom.rs', 'tmeet.rs']) {
    assert.match(tauriSource(`features/connectors/${connector}`), /"phase": "authorize", "code": "auth_failed"/, `${connector} error events must carry an error code`);
  }
  // DingTalk's error code travels on its FlowError (the org-level CLI block
  // gets its own `cli_data_access_disabled` code; everything else defaults to
  // `auth_failed`), so pin the emit's code field plus the default category.
  const dingtalk = tauriSource('features/connectors/dingtalk.rs');
  assert.match(dingtalk, /"phase": "authorize", "code": e\.code/, 'dingtalk error events must carry the FlowError code');
  assert.match(dingtalk, /code: "auth_failed"/, 'dingtalk FlowError must default to the auth_failed category');
  assert.match(dingtalk, /code: "cli_data_access_disabled"/, 'dingtalk org CLI block must carry its own stable code');
  // Source contract: every connector's error arm must consult BOTH the cancel
  // flag and the generation (cancel alone is cleared by the next reset), and
  // each file must gate at least two emit paths on the generation (the error
  // emit plus the QR emit) — deleting either wiring must fail here, not just
  // the mechanism unit test.
  for (const connector of ['feishu.rs', 'wecom.rs', 'dingtalk.rs', 'tmeet.rs']) {
    const src = tauriSource(`features/connectors/${connector}`);
    assert.match(src, /conn\.is_cancelled\(ID\)\s*\|\|\s*conn\.flow_stale\(ID, generation\)/, `${connector} error arm must guard on cancel OR a superseded generation`);
    assert.ok(
      (src.match(/flow_stale\(ID, generation\)/g) || []).length >= 2,
      `${connector} must consult the generation on both the error and the QR emit path`,
    );
  }
  // The wrapped QR emits (feishu register + authorize / dingtalk / tmeet) gate
  // on the same pair. Feishu has two QR phases, so require two wraps there:
  // the authorize emit once shipped with only a pre-parse guard, and a cancel
  // landing inside parse + QR rendering could still paint a dead device code
  // onto a newer round's card.
  assert.match(tauriSource('features/connectors/dingtalk.rs'), /!\(conn\.is_cancelled\(ID\) \|\| conn\.flow_stale\(ID, generation\)\)/);
  assert.match(tauriSource('features/connectors/tmeet.rs'), /!\(conn\.is_cancelled\(ID\) \|\| conn\.flow_stale\(ID, generation\)\)/);
  assert.ok(
    (feishu.match(/!\(conn\.is_cancelled\(ID\) \|\| conn\.flow_stale\(ID, generation\)\)/g) || []).length >= 2,
    'both feishu QR emits (register and authorize) must be wrapped in the cancel-or-stale guard at the emit site',
  );
  // Frontend: a late error event must not fabricate a flow card from null.
  assert.match(toolStore, /f \? applyConnectorFailure\(f, p, p\.phase\) : f\)/);
  // Frontend: the same guard family on the remaining fabrication points — a
  // late QR event, a connect-catch rejection after the card was closed, and
  // the connected listeners' done write (the smoke only exercises the error
  // path end-to-end, so these three are pinned at source level).
  assert.match(toolStore, /if \(!f\) return f;/, 'the qr listener must drop events onto a closed flow instead of fabricating a card');
  assert.match(toolStore, /f \? applyConnectorFailure\(f, e, stage\) : f\)/, 'the connect catch must not fabricate a card from a closed flow');
  assert.ok(
    (toolStore.match(/f \? \{ \.\.\.f, phase: 'done'/g) || []).length >= 2,
    'both connected listeners must guard the done write against a closed flow',
  );
  // Source contract: every pid-slot cleanup must be the compare-and-set. A
  // superseded round's plain set_pid(ID, None) would clear the pid a newer
  // round registered, making its cancel tree-kill a no-op (connector_cli.rs
  // unit-tests the CAS mechanism; this pins that every flow uses it).
  for (const connector of ['feishu.rs', 'wecom.rs', 'dingtalk.rs', 'tmeet.rs']) {
    const src = tauriSource(`features/connectors/${connector}`);
    assert.doesNotMatch(src, /set_pid\(ID, None\)/, `${connector} pid cleanup must use the clear_pid_if compare-and-set`);
    assert.match(src, /let pid = child\.id\(\);/, `${connector} must capture its child pid for the CAS clear`);
    assert.match(src, /clear_pid_if\(ID, pid\)/, `${connector} must clear the pid slot via clear_pid_if`);
  }
  // Source contract: a reconnect without an intervening cancel must not orphan
  // the previous round's registered child — begin's reset overwrites the pid
  // slot, which would make that child invisible to cancel's tree-kill and to
  // kill_all_pids at exit. Every begin therefore tree-kills the registered pid
  // before resetting (the smoke cannot exercise real child processes, so this
  // is pinned at source level like the other begin-time wiring).
  for (const connector of ['feishu.rs', 'wecom.rs', 'dingtalk.rs', 'tmeet.rs']) {
    const src = tauriSource(`features/connectors/${connector}`);
    assert.match(src, /if let Some\(pid\) = conn\.cancel\(ID\)/, `${connector} connect_begin must take the previous round's registered pid before reset`);
    assert.match(src, /kill_pid_tree\(pid\)/, `${connector} connect_begin must tree-kill the stale child`);
  }
  assert.match(source('features/settings/SettingsView.jsx'), /item\.title \|\| presetProviderLabel\(p, t\)/);

  // The model-save refusal keys ARE the SettingsRefusal wire contract: the
  // GUI maps the `[refusal:<code>]` token (app/commands/settings.rs) to
  // localized copy through exactly these keys. A Rust-side rename, a
  // dropped key in one language, or an extra dead key must fail HERE, not
  // silently degrade every save to raw English under the generic renderer
  // (frontend twin of the Rust refusal_token_carries_the_stable_code pin;
  // same dual-pin doctrine as the memory refusal surface and the deepseek
  // fold twins).
  // The Rust slices run on STRIPPED source too: a comment-shaped variant
  // line (e.g. a variant temporarily commented out inside the enum) must
  // not inflate the variant census into a false alarm — same doctrine as
  // the composer positives below.
  // Normalize CRLF before slicing: the as_str body extraction below scans
  // for a literal `'\n    }\n'` end marker, so a CRLF-checked-out source
  // would silently miss it and drop every wire code out of the census
  // (round-1014 review P3).
  const prefsSource = stripComments(tauriSource('platform/prefs/mod.rs')).replace(/\r\n/g, '\n');
  const implAt = prefsSource.indexOf('impl SettingsRefusal {');
  assert.ok(implAt > 0, 'impl SettingsRefusal block must exist');
  const asStrAt = prefsSource.indexOf('pub const fn as_str', implAt);
  assert.ok(asStrAt > 0, 'SettingsRefusal::as_str must exist');
  const asStrBody = prefsSource.slice(asStrAt, prefsSource.indexOf('\n    }\n', asStrAt));
  const wireCodes = [...asStrBody.matchAll(/=> "([a-z0-9_]+)"/g)].map(m => m[1]);
  assert.ok(
    wireCodes.length >= 11,
    `the wire-code census must find every SettingsRefusal variant (found ${wireCodes.length})`,
  );
  // The census regex only sees standard `=> "snake_case"` arms. A variant
  // declared outside that shape (block arm, concat!, non-snake spelling)
  // would silently drop out of wireCodes and out of the dictionary equality
  // below while still riding the wire as a token no dictionary covers —
  // the exact silent-English degradation this census exists to prevent.
  // The variant census closes that bypass for every variant DECLARED in the
  // standard `    Name,` shape (the rustfmt norm): the count-equality below
  // then forces any non-standard ARM back into the census first. Honest
  // residual (round-5 review): a variant declared in a non-standard shape
  // itself — a struct/tuple variant, two variants on one line, a
  // single-letter name — is invisible to the enumeration too, and paired
  // with a non-standard arm it bypasses both censuses and the digit-free
  // contract; that needs two simultaneous departures from the rustfmt norm,
  // so it stays a documented residual rather than a closed hole.
  const enumAt = prefsSource.search(/\bpub enum SettingsRefusal\s*\{/);
  assert.ok(enumAt > 0, 'SettingsRefusal must exist');
  const enumBody = prefsSource.slice(enumAt, prefsSource.indexOf('\n}', enumAt));
  const variants = [...enumBody.matchAll(/^ {4}([A-Z][A-Za-z0-9]+),\s*$/gm)].map(m => m[1]);
  assert.ok(
    variants.length >= 11,
    `the variant census must find every declared variant (found ${variants.length})`,
  );
  assert.equal(
    variants.length,
    wireCodes.length,
    'every declared SettingsRefusal variant must yield exactly one census-visible wire code — a variant outside the standard `=> "snake_case"` arm shape would bypass this census and the dictionaries silently',
  );
  // Round-6 review: two variants spelling the SAME wire code used to pass the
  // count assert above while the `new Set(wireCodes)` dictionary comparison
  // collapsed them to one key — the two refusals would silently share one
  // localized string. Require the wire codes themselves to be distinct.
  assert.equal(
    new Set(wireCodes).size,
    wireCodes.length,
    'every SettingsRefusal wire code must be distinct — two variants sharing one spelling would pass the variant count and the dictionary equality while degrading one refusal to another code copy',
  );
  // The spellings contract is digit-free, on purpose and for every FUTURE
  // code too: redact_secret blank-caps long tokens containing a digit, so a
  // digit-bearing wire code would render as [refusal:[REDACTED]] and the
  // frontend parser would never match it. Enforced here (not only in the
  // Rust pin, which enumerates the current codes by hand) so a further
  // variant cannot reintroduce the failure silently. Scope note (round-4-4
  // mutation-verified; honestly scoped at the round-5 review): the digit-free
  // check only sees CENSUS-VISIBLE spellings — a block-brace or otherwise
  // non-standard arm is invisible to the regex, and for a variant declared in
  // the standard shape the count-equality assert above is the detector that
  // forces such a variant back into the census first (a non-standard
  // DECLARATION plus a non-standard arm bypasses both — see the residual
  // note on the variant census above).
  assert.ok(
    wireCodes.every((code) => !/[0-9]/.test(code)),
    `refusal wire codes must be digit-free: redact_secret blank-caps long digit-bearing tokens (${wireCodes.join(', ')})`,
  );
  for (const lang of ['en', 'zh', 'ja']) {
    const map = dict[lang].uiSettingsDetail && dict[lang].uiSettingsDetail.modelSaveRefusals;
    assert.ok(map && typeof map === 'object' && !Array.isArray(map), `${lang} must carry uiSettingsDetail.modelSaveRefusals`);
    assert.deepEqual(
      Object.keys(map).sort((a, b) => a.localeCompare(b)),
      [...new Set(wireCodes)].sort((a, b) => a.localeCompare(b)),
      `${lang} modelSaveRefusals must equal the Rust wire codes exactly (no key dropped, none invented)`,
    );
    assert.ok(
      Object.values(map).every((value) => typeof value === 'string' && value.trim().length > 0),
      `${lang} modelSaveRefusals copy values must be non-blank — an empty or whitespace-only value passes the key census but falls through to the raw English body, the exact silent degradation this census exists to catch`,
    );
    // The renderer twins' floor target: saveFailureText/saveFailureBody fall
    // through to saveModelUnknownError (round-11) for an empty or
    // whitespace-only detail. The behavioral tests feed harness-local copy,
    // so deleting or blanking the key would silently re-open the
    // dangling-colon degradation the floor guards against (round-5 review).
    const unknownCopy = dict[lang].uiSettingsDetail.saveModelUnknownError;
    assert.ok(
      typeof unknownCopy === 'string' && unknownCopy.trim().length > 0,
      `${lang} uiSettingsDetail.saveModelUnknownError must be non-blank — both renderer twins floor empty details to it`,
    );
    // Round-1014 review: the generic wrapper the twins fall back to for an
    // unclassified detail is itself a dictionary entry (a per-language
    // template), but only its call SHAPE was pinned — deleting it from a
    // dictionary degraded every unclassified banner to the raw English
    // detail with no census signal. It ships as a template function.
    const genericWrapper = dict[lang].uiSettingsDetail.imageCapabilitySaveFailed;
    assert.ok(
      (typeof genericWrapper === 'function')
        || (typeof genericWrapper === 'string' && genericWrapper.length > 0),
      `${lang} uiSettingsDetail.imageCapabilitySaveFailed must exist — both renderer twins fall back to it for an unclassified detail; deleting it degrades the banner to the raw English detail`,
    );
  }
  // Round-1014 review: non-blank ≠ translated — a locale whose refusal copy
  // accidentally stayed the raw English string passes the blank census and
  // the key-parity census above. zh/ja must actually DIFFER from en for
  // every refusal key and the floor copy (en trivially matches itself; the
  // check targets the other two languages).
  const zhRefusals = dict.zh.uiSettingsDetail.modelSaveRefusals;
  const jaRefusals = dict.ja.uiSettingsDetail.modelSaveRefusals;
  for (const lang of ['zh', 'ja']) {
    const localizedRefusals = dict[lang].uiSettingsDetail.modelSaveRefusals;
    const englishRefusals = dict.en.uiSettingsDetail.modelSaveRefusals;
    const untranslated = wireCodes.filter((code) => localizedRefusals[code] === englishRefusals[code]);
    assert.deepEqual(
      untranslated,
      [],
      `${lang} modelSaveRefusals copy must be translated, not pasted English (identical to en: ${untranslated.join(', ') || '—'})`,
    );
    assert.notEqual(
      dict[lang].uiSettingsDetail.saveModelUnknownError,
      dict.en.uiSettingsDetail.saveModelUnknownError,
      `${lang} saveModelUnknownError must be translated, not pasted English`,
    );
  }
  // Round-2 review (item 7): differing from en alone lets a zh==ja paste
  // pass (ESLint duplicate detection is a mitigation, not a census). Require
  // zh and ja to differ from each other too for every refusal key and the
  // floor copy.
  const crossLocaleSame = wireCodes.filter((code) => zhRefusals[code] === jaRefusals[code]);
  assert.deepEqual(
    crossLocaleSame,
    [],
    `zh and ja modelSaveRefusals copy must differ from each other as well as from en (zh === ja: ${crossLocaleSame.join(', ') || '—'})`,
  );
  assert.notEqual(
    dict.zh.uiSettingsDetail.saveModelUnknownError,
    dict.ja.uiSettingsDetail.saveModelUnknownError,
    'zh and ja saveModelUnknownError must differ from each other',
  );
  // The composer's reasoning-effort save consumes the SAME save_model
  // command and its web-lane rejections arrive as Error objects carrying
  // the raw token — pin the localization wiring so the machine token can
  // never leak back into the composer UI (review follow-up). The positive
  // pins run on STRIPPED source (round-26 M9 doctrine, top of this file):
  // a commented-out live wiring would otherwise satisfy every match while
  // the composer renders raw error.message — the exact round-37 regression
  // this census exists to catch (mutation-verified round-38). The negative
  // bare-map anchor keeps its RAW twin: stripping could silently satisfy a
  // doesNotMatch.
  const composerSource = stripComments(source('features/settings/composer-shared.jsx'));
  const composerRaw = source('features/settings/composer-shared.jsx');
  assert.match(composerSource, /import \{ parseSaveRefusal, refusalCopyFor \} from '\.\/save-refusal-logic\.js'/);
  assert.match(composerSource, /parseSaveRefusal\(error\)/, 'the composer must classify saveModel rejections through the shared parser');
  assert.match(composerSource, /const refusalCopy = t\.uiSettingsDetail;/, 'the composer must hand refusalCopyFor the uiSettingsDetail CONTAINER — the selector reads .modelSaveRefusals off its argument, so passing the bare map resolves nothing (the round-37 regression this pins)');
  assert.doesNotMatch(composerRaw, /refusalCopyFor\(\s*t\.uiSettingsDetail\.modelSaveRefusals/, 'the bare map must never reach refusalCopyFor again');
  assert.match(composerSource, /refusalCopyFor\(refusalCopy, code\) \|\| t\.saveModelFailed/, 'a classified refusal must render localized copy; the token must never survive raw');
  // The raw parsed detail must not rejoin the composer's fallback chain
  // (round-39 review): Tauri's invoke rejects PLAIN strings, so an
  // unclassified failure string like "save_model: save settings failed: …"
  // would resurface the internal command prefix and English log prose.
  assert.doesNotMatch(composerSource, /refusalCopyFor\(refusalCopy, code\) \|\| message/, 'the composer must fall back straight to the localized generic copy — a raw unclassified message must never render');

  // The SettingsView side of the same wiring (round-4-4 review): the
  // behavioral pins exercise the shared helpers and the executed batch
  // driver runs the shipped join, but the FORM-SAVE and LOCAL-ROW-ADD
  // call sites have no executing test — a revert of any of them to a raw
  // `error.message` (or to the bare map) must fail here on STRIPPED
  // source, same doctrine as the composer pins above.
  const settingsViewWiring = stripComments(source('features/settings/SettingsView.jsx'));
  const bodyWiring = [...settingsViewWiring.matchAll(/saveFailureBody\(settingsCopy, e\)/g)].length;
  assert.equal(
    bodyWiring,
    1,
    'the batch partial reason join must classify through saveFailureBody with the uiSettingsDetail container — a raw e.message or bare-map revert would leak the machine token and English log prose into zh/ja',
  );
  const reloadFailureWiring = [...settingsViewWiring.matchAll(/saveFailureBody\(settingsCopy, reloadFailure, settingsCopy\.modelsListRefreshDegraded\)/g)].length;
  assert.equal(
    reloadFailureWiring,
    1,
    'the reload-only batch failure must localize through saveFailureBody with the refresh-degraded fallback so a raw token/prefix never leaks and an empty rejection does not render the model-save generic copy inside the refresh template',
  );
  assert.doesNotMatch(
    settingsViewWiring,
    /imageCapabilitySaveFailed\(\s*saveFailureBody/,
    'endpoint-add notices must not wrap saveFailureBody in imageCapabilitySaveFailed again — that double-wraps the floor and prefixes classified refusals with "Save failed:" (round-2 review item 4)',
  );
  const textWiring = [...settingsViewWiring.matchAll(/saveFailureText\(settingsCopy, /g)].length;
  assert.equal(
    textWiring,
    4,
    'the form-save banner, local-row-add banner, and both endpoint-add failure notices must render through saveFailureText with the uiSettingsDetail container',
  );
  // Round-6 review R1 (composed on the round-11 base): an Error('')/null
  // rejection must never render as the literal "Error"/"null" or vanish —
  // on this base the setters store a non-empty value (normalizeSaveError with
  // the saveModelUnknownError fallback) so the banner's `saveError &&` /
  // `localAddError &&` render gate holds; saveFailureText returns that already
  // floored saveModelUnknownError once without wrapping it a second time.
  // Pin the setter floors: storing a raw rejection would re-open the
  // dangling-colon/literal-"Error" degradation
  // (round-1014 review: reverting the setters to the raw `String(e.message)`
  // idiom left every node suite green while the banners degraded — these
  // source pins are the census that catches it).
  assert.match(
    settingsViewWiring,
    /setSaveError\(normalizeSaveError\(e, settingsCopy\.saveModelUnknownError\)\)/,
    'the form-save setter must floor the rejection through normalizeSaveError with the saveModelUnknownError fallback — a raw or non-floored value would render a dangling wrapper or the literal "Error"/"null" (round-6 review)',
  );
  assert.match(
    settingsViewWiring,
    /setLocalAddError\(normalizeSaveError\(error, settingsCopy\.saveModelUnknownError\)\)/,
    'the local-row-add setter must floor the rejection through normalizeSaveError with the saveModelUnknownError fallback — a raw or non-floored value would render a dangling wrapper or the literal "Error"/"null" (round-6 review)',
  );
}

console.log('UI language coverage tests passed');
