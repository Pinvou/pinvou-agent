#!/usr/bin/env node
/**
 * Regression checks for scheduled tasks, the chat bridges, and review transfer.
 *
 * Run: node --test pinvou3-app/tests/scheduled_tasks_unit.test.js
 * The scheduled-task page now exposes four templates (three office templates + the
 * "记忆整理" (memory organize) template; see the memory_organize kind assertion).
 */
const assert = require('assert');
const fs = require('fs');
const hostConsole = console;
const path = require('path');
const vm = require('vm');
// Node 24 resolves require() of synchronous ESM: share the one deferred
// helper with the .mjs behavioral tests instead of an inline copy.
const { deferred } = require('./helpers/deferred.mjs');

const indexHtml = [
  'app/main.jsx',
  'shared/i18n/zh.js', // 定时任务断言的中文文案在 zh 词典(拆分后)
  'shared/model-options.js',
  'components/layout/NavigationComponents.jsx',
  'features/chat/ChatView.jsx',
  'features/scheduled/ScheduledTasksView.jsx',
  'features/conversation/ConversationTimeline.jsx',
  'hooks/useConversationSecondClock.js' // second-level countdown tick has been consolidated into useConversationSecondClock
].map(file => fs.readFileSync(path.join(__dirname, '..', 'src', file), 'utf8')).join('\n');
// Derived from the bridge feature directory so a new feature file cannot be
// forgotten here again (a missing entry makes bridge.js throw
// "Tauri bridge feature not loaded" inside the harness).
const tauriBridgeFeatureNames = fs.readdirSync(path.join(__dirname, '..', 'src', 'platform', 'tauri', 'bridge'))
  .filter(name => name.endsWith('.js'))
  .map(name => name.slice(0, -3))
  .sort((a, b) => a.localeCompare(b));
const bridgeMessages = fs.readFileSync(
  path.join(__dirname, '..', 'src', 'shared', 'bridge-messages.js'),
  'utf8'
);
// The bridges delegate shared helpers to window.PinvouBridgeShared; index.html loads
// the shared payload before both bridges, so the concatenated harness source needs it first.
const bridgeSharedHelpers = fs.readFileSync(
  path.join(__dirname, '..', 'src', 'shared', 'bridge-shared-helpers.js'),
  'utf8'
);
// Test glue evaluated between the feature files and bridge.js: wrap every
// feature factory so its exported surface is captured verbatim. The dead-code
// cleanup removed some feature methods (readScheduledTask, loadScheduledTaskRuns,
// interruptAndSend, ...) from the assembled flat facade; the tests that exercise
// those paths call them through the captured feature surface instead — same
// function objects, same closures, identical behavior.
const captureFeatureSurfaceGlue = `
;(function () {
  const registry = window.__PINVOU_TAURI_BRIDGE_FEATURES__;
  const captured = window.__PINVOU_TEST_FEATURE_SURFACE__ = {};
  const contexts = window.__PINVOU_TEST_FEATURE_CONTEXTS__ = {};
  Object.keys(registry).forEach(function (name) {
    const factory = registry[name];
    registry[name] = function (context) {
      const feature = factory(context);
      captured[name] = feature;
      contexts[name] = context;
      return feature;
    };
  });
})();`;
const tauriBridge = [bridgeSharedHelpers, bridgeMessages,
    ...tauriBridgeFeatureNames.map(name => fs.readFileSync(path.join(__dirname, '..', 'src', 'platform', 'tauri', 'bridge', `${name}.js`), 'utf8')),
    captureFeatureSurfaceGlue,
    fs.readFileSync(path.join(__dirname, '..', 'src', 'platform', 'tauri', 'bridge.js'), 'utf8'),
  ].join('\n');
const webBridge = [
  bridgeSharedHelpers,
  bridgeMessages,
  fs.readFileSync(path.join(__dirname, '..', 'src', 'platform', 'web', 'bridge', 'turn-terminal.js'), 'utf8'),
  fs.readFileSync(path.join(__dirname, '..', 'src', 'platform', 'web', 'bridge.js'), 'utf8'),
].join('\n');
const scheduledTasksRust = fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'src', 'features', 'scheduled', 'tasks.rs'), 'utf8');
const scheduledBridge = fs.readFileSync(path.join(__dirname, '..', 'src', 'platform', 'tauri', 'bridge', 'scheduled.js'), 'utf8');
// Wave 2 把版本化存储层拆到 stores.rs；read-state 迁移（migrate→default）落该子模块。
const scheduledStoresRust = fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'src', 'features', 'scheduled', 'stores.rs'), 'utf8');
const scheduledTaskPromptRust = scheduledTasksRust.slice(
  scheduledTasksRust.indexOf('const SCHEDULED_TASK_CHAT_PROMPT'),
  scheduledTasksRust.indexOf('fn scheduled_automation_root')
);
const scheduledTemplateSource = indexHtml.slice(
  indexHtml.indexOf('const SCHEDULED_TASK_TEMPLATES'),
  indexHtml.indexOf('const ScheduledTasksView')
);
// Template copy (name/schedule/description/prompt) now lives only in the
// tri-lingual scheduledCopy.templateMap overlay; the component carries just
// ids/rrules/icons. Template-content assertions therefore target the overlay
// values from the zh dictionary.
const zhScheduledDict = fs.readFileSync(path.join(__dirname, '..', 'src', 'shared', 'i18n', 'zh.js'), 'utf8');
const zhScheduledTemplateMap = zhScheduledDict.slice(
  zhScheduledDict.indexOf('templateMap:{'),
  zhScheduledDict.indexOf('hostFilePicker:')
);
const scheduledTemplateContentSource = `${scheduledTemplateSource}\n${zhScheduledTemplateMap}`;
const scheduledViewSource = indexHtml.slice(
  indexHtml.indexOf('const ScheduledTasksView'),
  indexHtml.indexOf('export { ScheduledTasksView }')
);
const enScheduledDict = fs.readFileSync(path.join(__dirname, '..', 'src', 'shared', 'i18n', 'en.js'), 'utf8');
const jaScheduledDict = fs.readFileSync(path.join(__dirname, '..', 'src', 'shared', 'i18n', 'ja.js'), 'utf8');
// Issue #821: the CRON subset validator is a feature module so the
// cross-surface contract (creation_requests.rs + server.py) is
// behavior-tested here, not only source-pinned.
const scheduleCronExpr = require('../src/features/scheduled/schedule-cron-expr.js');
// (#900 review P2) the RRULE field grammar behind the schedule editor —
// parse/project/build the stored rule, mirroring the backend's trim.
const scheduleRruleFields = require('../src/features/scheduled/schedule-rrule-fields.js');
const scheduleRruleFieldsSrc = fs.readFileSync(
  path.join(__dirname, '..', 'src', 'features', 'scheduled', 'schedule-rrule-fields.js'),
  'utf8'
);

function mustContain(text) {
  assert.ok(
    indexHtml.includes(text) || tauriBridge.includes(text),
    `expected scheduled tasks sources to contain: ${text}`
  );
}

function mustNotContain(text) {
  assert.ok(
    !indexHtml.includes(text) && !tauriBridge.includes(text),
    `expected scheduled tasks sources to not contain: ${text}`
  );
}

assert.ok(
  /scheduledPlans:\s*'定时任务'/.test(indexHtml),
  'left sidebar label should be 定时任务'
);
assert.ok(
  /const ScheduledTasksView\s*=/.test(indexHtml),
  'ScheduledTasksView component should exist'
);
assert.ok(
  /currentView === 'scheduled'/.test(indexHtml),
  'App should render the scheduled view'
);
assert.ok(
  /currentView === 'scheduled'\s*&&\s*\(\s*[\s\S]{0,1200}scheduledRunContext[\s\S]{0,800}<ChatView[\s\S]{0,1600}<LazyScheduledTasksView/.test(indexHtml),
  'a scheduled run should reuse the full ChatView inside the scheduled route'
);
assert.ok(
  /data-current-view=\{currentView\}/.test(indexHtml),
  'the app root should expose the committed route for smoke tests'
);
assert.ok(
  /data-testid="scheduled-page"/.test(indexHtml),
  'scheduled page should expose a stable smoke-test hook'
);
assert.ok(
  !/data-testid="scheduled-list-delete"/.test(indexHtml) &&
  /data-testid="scheduled-detail-delete"/.test(indexHtml),
  'delete action should live in task details instead of the scheduled task list'
);
assert.ok(
  /data-testid="scheduled-detail"/.test(indexHtml),
  'scheduled task details should be a secondary selected-task state'
);
assert.ok(
  /没有匹配的定时任务/.test(indexHtml),
  'scheduled tasks should render an empty state by default'
);
assert.ok(
  /const renderTaskRow[\s\S]*?return\s*\(\s*<div/.test(indexHtml),
  'scheduled task rows should render a non-button root container'
);
mustContain("loadScheduledTasks");
mustContain("readScheduledTask");
mustContain("startScheduledTaskChat");
mustContain("scheduledTasks:");
mustContain("scheduledTaskCreationSessionId: null");
mustContain("scheduledTaskPendingGuide: null");
mustContain("scheduledRunContext: null");
mustContain("selectedScheduledTaskId: null");
mustContain("openScheduledRunChat");
mustContain("exitScheduledRunChat");
mustContain("selectScheduledTask");
mustContain("refreshScheduledTaskData");
mustContain("navigateFromScheduledRun");
mustContain("invoke(\"list_scheduled_tasks\")");
mustContain("scheduled_task:run_updated");
assert.ok(
  /const selectedId = appState\.selectedScheduledTaskId \|\| null/.test(indexHtml),
  'scheduled selection must live above the remounted ScheduledTasksView'
);
assert.ok(
  /refreshScheduledTaskData\(100\)\.catch\(\(\) => \{\}\);[\s\S]{0,200}useIntervalWhen\(\(\) => \{[\s\S]{0,160}refreshScheduledTaskData\(100\)\.catch\(\(\) => \{\}\);[\s\S]{0,40}\}, 3000, !!\(bridge && bridge\.scheduled\.refreshScheduledTaskData\)\)/.test(indexHtml),
  'the three-second fallback (shared useIntervalWhen since #817 B3) must refresh tasks, selected detail, and runs through one bridge transaction, gated on the bridge capability'
);
// r3 复审:创建表单的窗口级 Escape 与迁移后的确认层同视图共存,IME 组合中的
// Escape(取消候选词)必须与全应用一致地不关闭本层(busyAction 守卫保持)。
assert.ok(
  /const closeOnEscape = \(event\) => \{[\s\S]{0,200}if \(event\.key === 'Escape' && !busyAction && !isImeComposing\(event\)\) setCreateForm\(null\);/.test(scheduledViewSource),
  'the scheduled create dialog Escape must stay busy-guarded and IME-guarded (r3 review)'
);
assert.ok(
  /const handleSwitchSession = useCallback\(async \(id\) => \{[\s\S]{0,220}runBrowserUiTransition[\s\S]{0,260}setCurrentView\('chat'\)[\s\S]{0,180}await bridge\.sessions\.switchToSession\(id\)[\s\S]{0,180}!switched \|\| !isCurrent\(\)[\s\S]{0,260}channel: 'session'[\s\S]{0,100}hideMode: 'workspace'[\s\S]{0,80}serialize: true/.test(indexHtml),
  'ordinary session navigation must hide the native browser before publishing the chat route and loading the remote session'
);
assert.ok(
  /const navigateFromScheduledRun = useCallback\(async \(nextView[\s\S]{0,520}runBrowserUiTransition[\s\S]{0,260}await bridge\.scheduled\.exitScheduledRunChat\(\)[\s\S]{0,160}!exited \|\| !isCurrent\(\)[\s\S]{0,260}setCurrentView\(nextView\)[\s\S]{0,560}hideMode: bs && bs\.scheduledRunContext[\s\S]{0,80}'workspace'/.test(indexHtml),
  'leaving a scheduled run must hide the native browser before restoring its return session and publishing the next route'
);
assert.ok(
  /onBackScheduledRun=\{\(\) => navigateFromScheduledRun\('scheduled'\)\}/.test(indexHtml),
  'scheduled back navigation must await restoration before committing the Scheduled route'
);
assert.ok(
  /async function startScheduledTaskChat\(\)\s*\{[\s\S]*?(?:var|const|let) prompt = await invoke\("scheduled_task_chat_prompt"\);[\s\S]*?await createNewSession\(\);[\s\S]*?state\.scheduledTaskPendingGuide = prompt;[\s\S]*?prefillComposer\(/s.test(tauriBridge),
  'startScheduledTaskChat should stash the guide and prefill the composer instead of auto-sending'
);
assert.ok(
  !/await sendMessage\(prompt/.test(tauriBridge),
  'startScheduledTaskChat must not auto-send the guide prompt as a chat message'
);
assert.ok(
  /payloadText = state\.scheduledTaskPendingGuide \+ "\\n\\n" \+ text/.test(tauriBridge),
  'the guide should only be prepended to the model payload, never to the displayed text'
);
assert.ok(
  /restrictTools = true/.test(tauriBridge) && /restrictTools: !!restrictTools/.test(tauriBridge),
  'scheduled-task creation chat should disable model tools while collecting the draft'
);
[
  "activeScheduledTaskRun",
  "completeScheduledTaskRun",
  "createScheduledTaskRunSession",
  "scheduled_task:dispatch",
  "complete_scheduled_task_run",
  "sourceSessionId",
  "collectTurnOutputPaths",
].forEach(function (obsolete) {
  assert.ok(!tauriBridge.includes(obsolete), `frontend bridge should no longer contain ${obsolete}`);
});
assert.ok(
  /model:\s*value\.model\s*\?\s*String\(value\.model\)\s*:\s*null/.test(tauriBridge),
  'normalized scheduled-task drafts should retain an explicit model wire name'
);
assert.ok(
  /modelId:\s*value\.modelId\s*\?/.test(tauriBridge) &&
    /SCHEDULED_TASK_WRITABLE_FIELDS = \["name", "prompt", "rrule", "model", "modelId", "paused"\]/.test(tauriBridge) &&
    /pub model_id: Option<String>/.test(scheduledTasksRust),
  'scheduled tasks should carry a stable saved-model id through the frontend bridge and backend DTO'
);
assert.ok(
  /function asScheduledTaskDraft\(d\)[\s\S]{0,320}mode:\s*'yolo'/.test(indexHtml) &&
    !/function asScheduledTaskDraft\(d\)[\s\S]{0,320}d\.mode/.test(indexHtml),
  'chat-rendered scheduled drafts should normalize their mode to Yolo immediately'
);
assert.ok(
  /function lockScheduledTaskDraftModel\(draft\)[\s\S]{0,260}draft\.model = draft\.model \|\| \(active && active\.model\)/.test(tauriBridge) &&
    /draft\.modelId = draft\.modelId \|\| \(active && active\.id\)/.test(tauriBridge),
  'the final draft should lock the active saved model wire name and stable model id before creation'
);
assert.ok(
  /pub struct ScheduledRunDto[\s\S]*?pub session_id: Option<String>/.test(scheduledTasksRust),
  'scheduled run DTO should include the chat session for that run'
);
assert.ok(
  /pub struct ScheduledTaskDto[\s\S]*?pub has_unread_runs: bool/.test(scheduledTasksRust),
  'scheduled task DTO should aggregate unread completed run conversations'
);
assert.ok(
  /pub struct ScheduledTaskDto[\s\S]*?pub is_running: bool/.test(scheduledTasksRust),
  'scheduled task DTO should aggregate queued or running executions'
);
assert.ok(
  /pub struct ScheduledRunDto[\s\S]*?pub unread: bool/.test(scheduledTasksRust),
  'each scheduled run DTO should expose its own unread conversation state'
);
assert.ok(
    /MAX_SCHEDULED_RUN_SESSION_OWNERS\s*=\s*64/.test(tauriBridge) &&
    // 合并后 pruneScheduledRunSessionOwners 取 web 镜像正文，上界常量经惰性单元格读取（.value）。
    /function pruneScheduledRunSessionOwners\([\s\S]{0,1800}MAX_SCHEDULED_RUN_SESSION_OWNERS(?:\.value)?; i < ids\.length; i\+\+/.test(tauriBridge) &&
    /function scheduledRunOwnerPriority\([\s\S]{0,260}activeSessionId[\s\S]{0,260}scheduledRunContext[\s\S]{0,120}return 3/.test(tauriBridge),
  'scheduled run owner tombstones should have a fixed 64-entry LRU bound'
);
assert.ok(
  indexHtml.includes('data-testid="scheduled-task-unread"') && /task\.hasUnreadRuns/.test(indexHtml) &&
    indexHtml.includes('data-testid="scheduled-run-unread"') && /item\.unread/.test(indexHtml),
  'blue dots should represent unread run conversations at task and run level'
);
assert.ok(
  indexHtml.includes('data-testid="scheduled-nav-unread"') &&
    /const scheduledUnread = !!\(bs && \(\(bs\.scheduledTasks \|\| \[\]\)\.some\(task => task\.hasUnreadRuns\)\s+\|\|\s+\(bs\.scheduledTaskRecentRuns \|\| \[\]\)\.some\(run => run && run\.unread\)\)\);/.test(indexHtml) &&
    /unread=\{scheduledUnread\}/.test(indexHtml),
  'the Scheduled sidebar item should aggregate unread completed runs across tasks, including retained runs of deleted tasks'
);
assert.ok(
  /scheduled_task:run_updated[\s\S]{0,180}scheduleScheduledRunRefresh\(\)/.test(tauriBridge) &&
    /function scheduleScheduledRunRefresh\([\s\S]{0,900}refreshScheduledTaskData\(100\)[\s\S]{0,320}loadScheduledTaskRecentRuns\(\)/.test(tauriBridge) &&
    /async function init\(\)[\s\S]{0,1200}loadScheduledTasks\(\)\.catch/.test(tauriBridge),
  'run updates should debounce a global task and run refresh regardless of the current page'
);
assert.ok(
  /if \(automationId && runId && runStatus === "completed"\)/.test(tauriBridge) &&
    /fn ensure_scheduled_run_can_be_marked_viewed[\s\S]{0,420}AutomationRunStatus::Completed/.test(scheduledTasksRust),
  'only opening a completed run conversation may persist its viewed state'
);
assert.ok(
  /SCHEDULED_RUN_READ_STATE_SCHEMA_VERSION:\s*u32\s*=\s*2/.test(scheduledTasksRust) &&
    /impl VersionedRegistry for ScheduledRunReadRegistry[\s\S]{0,700}?fn migrate\([\s\S]*?Self::default\(\)/.test(scheduledStoresRust),
  'legacy read receipts must be reset because they may have been written before completion'
);
assert.ok(
  indexHtml.includes('data-testid="scheduled-task-running"') && /task\.isRunning/.test(indexHtml) &&
    indexHtml.includes('data-testid="scheduled-run-running"') && /queued|running/.test(indexHtml),
  'spinners should appear only on running task and run-history rows'
);
assert.ok(
  /data-testid="scheduled-task-summary"/.test(indexHtml) &&
    /nextRunAt/.test(indexHtml) && /scheduledCopy\.nextRun/.test(indexHtml) && /scheduledCopy\.secondsAfter/.test(indexHtml) &&
    /setInterval\([\s\S]{0,160}1000/.test(indexHtml),
  'active task rows should show the exact next run and a live seconds countdown'
);
assert(
  /scheduled-task-next-run/.test(indexHtml) && /font-semibold/.test(indexHtml) && /text-\[#1769B0\]/.test(indexHtml),
  'active task rows should visually distinguish the next run from the schedule label'
);
assert.ok(
  /editor\.interval/.test(indexHtml) &&
    /editor\.repeat === 'hourly' \? scheduledCopy\.startTime : scheduledCopy\.time/.test(indexHtml) &&
    /const hasTimeAnchor = fields\.BYHOUR != null \|\| fields\.BYMINUTE != null/.test(scheduleRruleFieldsSrc) &&
    /previousEditor\.hasTimeAnchor/.test(scheduleRruleFieldsSrc) &&
    /placeholder=.*scheduledCopy\.setStart/.test(indexHtml) &&
    !indexHtml.includes("repeat === 'minutely'"),
  'hourly schedules should expose an optional start anchor without migrating legacy rules implicitly'
);
assert.ok(
  !/data-testid="scheduled-detail-pick-folder"/.test(indexHtml) &&
    !/data-testid="scheduled-live-project"/.test(indexHtml) &&
    !/scheduled-workspace-required/.test(indexHtml),
  'the external-directory setting is gone: no folder picker, project field, or workspace-required hint'
);
assert.ok(
    /data-testid="scheduled-filter-tabs"/.test(indexHtml) &&
    /data-testid="scheduled-list-intro"/.test(indexHtml) &&
    /\{renderTemplateSuggestions\(\)\}[\s\S]{0,120}(?:<MyTasksSection className="mb-0" \/>|\{MyTasksSection\(\)\})/.test(indexHtml) &&
    /const DetailTaskDialog = \(\) => (?:!\(selected && detailForm\) \? null|\(selected && detailForm\) \? renderModal\()/.test(indexHtml) &&
    /const renderModal = node => modalPortalTarget \? createPortal\(node, modalPortalTarget\) : node/.test(indexHtml) &&
    /DetailTaskDialog = \(\) => (?:!\(selected && detailForm\) \? null :|\(selected && detailForm\) \?) ?renderModal\(/.test(indexHtml) &&
    /role="dialog"/.test(indexHtml) &&
    /data-testid="scheduled-detail-toolbar"/.test(indexHtml) &&
    /data-testid="scheduled-detail-close"/.test(indexHtml) &&
    !/data-testid="scheduled-detail-menu"/.test(indexHtml) &&
    !/data-testid="scheduled-detail-menu-popover"/.test(indexHtml) &&
    !/data-testid="scheduled-detail-toggle"/.test(indexHtml) &&
    /flex shrink-0 flex-wrap items-center justify-between/.test(indexHtml) &&
    /data-testid="scheduled-run-now"[\s\S]{0,720}scheduledCopy\.runNow/.test(indexHtml) &&
    /data-testid="scheduled-open-folder"[\s\S]{0,520}scheduledCopy\.openFolder/.test(indexHtml) &&
    !/data-testid="scheduled-detail-cancel"/.test(indexHtml) &&
    /data-testid="scheduled-detail-save"[\s\S]{0,320}scheduledCopy\.save/.test(indexHtml) &&
    /scheduled-detail-delete[\s\S]{0,1400}scheduled-detail-save/.test(indexHtml) &&
    /data-testid="scheduled-detail-delete"/.test(indexHtml) &&
    /data-testid="scheduled-detail-prompt"/.test(indexHtml) &&
    /testId="scheduled-live-model"/.test(indexHtml) &&
    /data-testid="scheduled-detail-settings"/.test(indexHtml) &&
    !/data-testid="scheduled-detail-frequency"/.test(indexHtml),
  'the list home should stay visible while configured-task editing opens in a modal with direct actions'
);
assert.ok(
  !/>权限</.test(indexHtml) &&
    !indexHtml.includes("['allowShell', 'Shell']") &&
    !indexHtml.includes("['trustMode', '信任模式']"),
  'scheduled task details must not expose task-level permission controls'
);
assert.ok(
  /async function openRunChat\(run\)[\s\S]*?bridge\.scheduled\.openScheduledRunChat\(run,\s*detail \|\| selected\)/.test(indexHtml),
  'scheduled run history rows should open the run chat session'
);
assert.ok(
  !/data-testid="scheduled-run-mode"/.test(indexHtml) &&
    !/data-testid="scheduled-live-mode"/.test(indexHtml) &&
    /function scheduledTaskBackendInput\(input\)/.test(tauriBridge) &&
    /(?:var|const|let) backendInput = \{ mode: "yolo" \}/.test(tauriBridge) &&
    // lane-merge wave 3: createScheduledTask 也已随 FE14 合并进
    // bridge-shared-helpers.js 的 sharedBridgeBase（updateScheduledTask 早已合并）；
    // 两个共享写路径都经由 deps 注入的同一份 scheduledTaskBackendInput ——
    // mode 必须只在这一个拦截点被强制为 "yolo"。
    (scheduledBridge.match(/scheduledTaskBackendInput\(input\)/g) || []).length === 1 &&
    (bridgeSharedHelpers.match(/scheduledTaskBackendInput\(input\)/g) || []).length === 2,
  'scheduled tasks should hide mode controls and force Yolo on every write'
);
assert.ok(
  !/data-testid="scheduled-yolo-mode"/.test(scheduledViewSource) &&
    !scheduledViewSource.includes('执行模式') &&
    scheduledViewSource.includes('testId="scheduled-live-model"') &&
    scheduledViewSource.includes('testId="scheduled-live-repeat"') &&
    scheduledViewSource.includes('testId="scheduled-live-interval"') &&
    scheduledViewSource.includes('testId="scheduled-live-time"'),
  'the detail view should keep model and schedule in one settings card without an execution-mode row'
);
assert.ok(
  /HOURLY_INTERVAL_OPTIONS\s*=\s*Array\.from\(\{ length: 24 \}/.test(indexHtml) &&
    /scheduleEditor\.repeat === 'hourly'[\s\S]{0,500}data-testid="scheduled-live-interval-row"/.test(scheduledViewSource) &&
    /onChange=\{value => editSchedule\('interval', value\)\}/.test(scheduledViewSource),
  'hourly schedules should expose a themed 1-24 hour interval selector'
);
assert.ok(
  /const byday = days\.length \? `;BYDAY=\$\{days\.join\(','\)\}` : '';/.test(scheduleRruleFieldsSrc) &&
    /FREQ=HOURLY;INTERVAL=\$\{Math\.max\(1, interval \|\| 1\)\}\$\{byday\}\$\{anchor\}/.test(scheduleRruleFieldsSrc),
  'hourly schedule edits must carry inherited BYDAY restrictions into the rule instead of silently dropping them; the Rust scheduler honors BYDAY when triggering hourly tasks'
);
assert.ok(
  /SCHEDULED_TASK_WRITABLE_FIELDS\s*=\s*\["name", "prompt", "rrule", "model", "modelId", "paused"\]/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS[^;]*allowShell/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS[^;]*trustMode/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS[^;]*autoApprove/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS[^;]*cwds/.test(tauriBridge),
  'the frontend wire boundary should allow-list task fields and reject permission or directory inputs'
);
assert.ok(
  !/async function openRunChat\(run\)[\s\S]{0,420}opened && onOpenChat/.test(indexHtml),
  'opening a run must not leave the scheduled route'
);
assert.ok(
  !/data-testid="scheduled-draft-editor"/.test(indexHtml) &&
    !/data-testid="scheduled-draft-confirm"/.test(indexHtml) &&
    !/const ScheduledTaskDraftCard/.test(indexHtml),
  'scheduled tasks should not have a separate draft confirmation surface'
);
assert.ok(
  /data-testid="scheduled-live-title"/.test(indexHtml) &&
    /data-testid="scheduled-live-prompt"/.test(indexHtml) &&
    /testId="scheduled-live-model"/.test(indexHtml) &&
    /testId="scheduled-live-repeat"/.test(indexHtml) &&
    /testId="scheduled-live-interval"/.test(indexHtml) &&
    /testId="scheduled-live-day"/.test(indexHtml) &&
    /testId="scheduled-live-time"/.test(indexHtml),
  'the selected task detail should be the live editable surface'
);
assert.ok(
  /const ScheduledSelect =/.test(indexHtml) &&
    /aria-haspopup="listbox"/.test(indexHtml) &&
    /document\.addEventListener\('pointerdown', closeOutside\)/.test(indexHtml) &&
    /event\.key === 'Escape'/.test(indexHtml) &&
    !/<select data-testid="scheduled-live-(?:model|repeat)"/.test(indexHtml),
  'Scheduled model and frequency controls should use the themed keyboard-dismissible popover'
);
assert.ok(
  !/<ScheduledSelect\b(?:(?!\/>)[\s\S])*?(?:testId="scheduled-live-model"|testId=\{`\$\{prefix\}-(?:repeat|day)`\})(?:(?!\/>)[\s\S])*?\/>\s*<ChevronRight\b/.test(scheduledViewSource),
  'scheduled selectors should not render a second inert chevron outside their trigger'
);
assert.ok(
  /const iosInsetSurface =/.test(indexHtml) &&
    /data-testid="scheduled-create-settings" className=\{`overflow-visible rounded-\[16px\] \$\{iosInsetSurface\}`\}/.test(indexHtml) &&
    /data-testid="scheduled-detail-settings" className=\{`overflow-visible rounded-\[16px\] \$\{iosInsetSurface\}`\}/.test(indexHtml) &&
    /data-testid="scheduled-detail-actions-group" className=\{`overflow-hidden rounded-\[16px\] \$\{iosInsetSurface\}`\}/.test(indexHtml) &&
    /data-testid="scheduled-run-history-list" className=\{`overflow-hidden rounded-\[12px\] \$\{iosHistorySurface\}`\}/.test(indexHtml) &&
    /fixed z-\[1000\][\s\S]{0,120}rounded-\[12px\] border/.test(indexHtml) &&
    /fixed z-\[1000\][\s\S]{0,120}rounded-\[14px\] border/.test(indexHtml) &&
    // #817 B1: the delete confirmation itself moved to the shared ConfirmDialog
    // (shadow-2xl card, no border) — the floating-surface-border rule above now
    // applies to the two popover surfaces; the confirm must at least keep the
    // app's topmost confirm z-index.
    /<ConfirmDialog\s+testid="scheduled-detail-delete-confirmation"[\s\S]{0,240}zIndexClass="z-\[300\]"/.test(scheduledViewSource),
  'embedded scheduled task form groups should not have outer borders, while floating surfaces keep borders'
);
assert.ok(
  /const modelOptions = savedModels\.map\(model => \(\{[\s\S]{0,120}value:\s*model\.id/.test(indexHtml) &&
    /<ScheduledSelect value=\{detailForm\.modelId \|\| ''\} options=\{modelOptions\}/.test(indexHtml) &&
    /modelId:\s*activeModel && activeModel\.id/.test(indexHtml),
  'scheduled model selection should use saved model ids and submit modelId with the wire model'
);
assert.ok(
  /label:\s*selectorMainLabel\(model, t\)/.test(indexHtml) &&
    !/label:\s*model\.name && model\.name !== model\.model \?/.test(indexHtml),
  'scheduled model selection should display the wire model instead of stale display names'
);
assert.ok(
  /footerAction, alwaysCommit = false,/.test(indexHtml) &&
    /if \(alwaysCommit \|\| !active\) onChange\(option\.value\);/.test(indexHtml) &&
    /onChange=\{value => editModel\(value\)\} alwaysCommit/.test(indexHtml) &&
    (indexHtml.match(/alwaysCommit/g) || []).length === 3,
  're-selecting the already-active model option must re-commit the binding: ' +
    'an in-place edited model config keeps its id while its wire name changes, ' +
    'and the engine rejects the stale binding snapshot until the task is re-saved'
);
assert.ok(
  !/data-testid="scheduled-task-pin"/.test(indexHtml) &&
    !/data-testid="scheduled-task-actions"/.test(indexHtml) &&
    !/data-testid="scheduled-task-action-menu"/.test(indexHtml) &&
    !/data-testid="scheduled-detail-actions"/.test(indexHtml) &&
    /scheduledRunHistory\.map/.test(indexHtml) &&
    /<RecentItem[\s\S]{0,900}chat=\{chat\}[\s\S]{0,900}handleOpenScheduledRunShortcut\(c\.scheduledRun\)/.test(indexHtml) &&
    /onContextMenu=\{openContextMenu\}/.test(indexHtml) &&
    /onTogglePinned && onTogglePinned\(chat\.id, !chat\.pinned\)/.test(indexHtml) &&
    /setConfirming\(true\)/.test(indexHtml) &&
    /renameSession\(id, title\)/.test(indexHtml),
  'scheduled run record operations belong to the sidebar RecentItem, not the scheduled task definition list'
);
assert.ok(
    /multiple = false, minSelected, onClose, emptyLabel, separator,/.test(indexHtml) &&
    /aria-multiselectable=\{multiple \|\| undefined\}/.test(indexHtml) &&
    /const lastRequiredSelection = multiple && active && selectedValues\.length <= minSelected/.test(indexHtml) &&
    /onChange=\{values => editSchedule\('days', values\)\} multiple minSelected=\{1\}/.test(indexHtml) &&
    /onClose=\{\(\) => setScheduleRepeatIntent\(null\)\}/.test(indexHtml) &&
    /WEEKDAY_CODES\.filter\(day => requested\.has\(day\)\)/.test(scheduleRruleFieldsSrc),
  'weekly schedules should support an ordered one-to-seven day multi-select, reject empty selections, and normalize presets after the menu closes'
);
assert.ok(
  /const ScheduledTimeWheel =/.test(indexHtml) &&
    /scrollSnapType: 'y mandatory'/.test(indexHtml) &&
    /const WheelColumn = [\s\S]{0,1800}\}, \[value\]\);/.test(indexHtml) &&
    !/type="time"/.test(indexHtml) &&
    !indexHtml.includes('独立会话'),
  'time editing should use the iOS-style wheel picker and the detail panel drops the static session row'
);
assert.ok(
  /setSaveState\(Object\.keys\(pendingPatchRef\.current\)\.length \? 'editing' : 'saved'\)/.test(indexHtml) &&
    /const failureIsCurrent = Object\.keys\(payload\)\.some/.test(indexHtml) &&
    /mountedRef\.current && failureIsCurrent/.test(indexHtml),
  'an older autosave completion must not flash an error over newer pending edits'
);
assert.ok(
  /editable=\{!busy && !isMultiAgentReadOnly && item\.id === lastUserId\}/.test(indexHtml) &&
    !/async function editLastTurn\(newText\)[\s\S]{0,420}isScheduledRunSession\(state\.activeSessionId\)\) return false/.test(tauriBridge) &&
    !indexHtml.includes('定时运行使用创建时锁定的模型'),
  'a scheduled run opened from history should use the ordinary chat editor and composer controls'
);
assert.ok(
  /function startTemplate\(template\)[\s\S]{0,900}setCreateForm\(\{[\s\S]{0,260}templateId:\s*template\.id[\s\S]{0,260}name:\s*template\.name[\s\S]{0,260}prompt:\s*template\.prompt[\s\S]{0,260}rrule:\s*template\.rrule/.test(indexHtml) &&
    !/function saveDraft\(/.test(indexHtml),
  'clicking a template should open the second-level creation sheet with template fields prefilled'
);
assert.ok(
  /data-testid="scheduled-create-dialog"/.test(indexHtml) &&
    /data-testid="scheduled-create-close"/.test(indexHtml) &&
    /data-testid="scheduled-create-name"/.test(indexHtml) &&
    /data-testid="scheduled-create-prompt"/.test(indexHtml) &&
    /testId="scheduled-create-repeat"/.test(indexHtml) &&
    /data-testid="scheduled-create-submit"/.test(indexHtml) &&
    /<span[^>]*>\{scheduledCopy\.taskName\}<\/span>/.test(indexHtml) &&
    /disabled=\{!!busyAction \|\| !String\(createForm\.name/.test(indexHtml) &&
    /async function startBlankTask\(\)[\s\S]{0,1200}setCreateForm\(/.test(indexHtml) &&
    /selectAfterCreate:\s*false/.test(indexHtml) &&
    /async function submitCustomTask\(event\)[\s\S]{0,1600}bridge\.scheduled\.createScheduledTask\(/.test(indexHtml),
  'custom creation should collect a valid task in a dialog before creating it'
);
assert.ok(
  /(?:var|const|let) selectAfterCreate = !input \|\| input\.selectAfterCreate !== false/.test(tauriBridge) &&
    /if \(!created \|\| !created\.id\)/.test(tauriBridge) &&
    /if \(selectAfterCreate\) selectScheduledTask\(created\.id\)/.test(tauriBridge) &&
    /if \(selectAfterCreate\) state\.scheduledTaskDetail = created/.test(tauriBridge),
  'scheduled creation dialogs should be able to create without immediately opening the edit sheet'
);
assert.ok(
  tauriBridge.includes('preserveInterruptedAssistantPresentation') &&
    webBridge.includes('preserveInterruptedAssistantPresentation') &&
    tauriBridge.includes('item.interruptedDisplayOnly = true') &&
    webBridge.includes('item.interruptedDisplayOnly = true'),
  'desktop and Web bridges must share the display-only interrupted response behavior'
);
assert.ok(
  /provenance === "runtime" \|\| provenance === "subagent_handoff"|\["runtime", "subagent_handoff"(?:, "[a-z_]+")*\]\.includes\(provenance\)/.test(tauriBridge) &&
    /provenance === "runtime" \|\| provenance === "subagent_handoff"|\["runtime", "subagent_handoff"(?:, "[a-z_]+")*\]\.includes\(provenance\)/.test(webBridge),
  'desktop and Web bridges must both hide internal runtime and sub-agent handoff messages'
);
assert.ok(
  tauriBridge.includes('!snapshotAlreadyCoversTurn && !hideInternalRuntimeMessage') &&
    webBridge.includes('!snapshotAlreadyCoversTurn && !hideInternalRuntimeMessage'),
  'desktop and Web live event paths must not render internal runtime messages'
);
assert.ok(
  /请一次只问我一个问题[\s\S]*1\.[\s\S]*2\./.test(scheduledTaskPromptRust) &&
    !/\n3\./.test(scheduledTaskPromptRust) &&
    !scheduledTaskPromptRust.includes('autoApprove') &&
    scheduledTaskPromptRust.includes('不需要询问工作目录或权限设置') &&
    !scheduledTaskPromptRust.includes('allowShell') &&
    !scheduledTaskPromptRust.includes('trustMode') &&
    !scheduledTaskPromptRust.includes('cwds'),
  'backend prompt should include the guided-chat checklist without approval or workspace questions'
);
assert.ok(
  scheduledTaskPromptRust.includes("FREQ=HOURLY;INTERVAL=6") &&
    scheduledTaskPromptRust.includes("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30") &&
    scheduledTaskPromptRust.includes("FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30"),
  'backend prompt should include supported rrule examples'
);
assert.ok(
  scheduledTaskPromptRust.includes("FREQ=ONCE;AT=2027-06-01T09:30") &&
    scheduledTaskPromptRust.includes("如果用户指定的一次性时刻已经过去，必须先和用户确认改成未来的时刻，不要输出草稿。") &&
    scheduledTaskPromptRust.includes("不要带 Z 或时区偏移后缀"),
  'backend prompt must teach once-only schedules, reject past one-shot times, and pin AT to local wall-clock format'
);
assert.ok(
  scheduleRruleFieldsSrc.includes("fields.FREQ === 'ONCE'") &&
    scheduledViewSource.includes("scheduledCopy.repeatOptions.once"),
  'the schedule editor must recognize one-shot rules instead of rewriting them into recurrences'
);
// Issue #821: CRON rules get their own editor mode; the weekly fallback
// that silently rewrote them on save must be unreachable for FREQ=CRON.
// The routing pin targets the buildCronRrule call itself so neutering the
// guard (falling back to the weekly builder) fails the assert.
assert.ok(
  scheduleRruleFieldsSrc.includes("fields.FREQ === 'CRON'") &&
    scheduleRruleFieldsSrc.includes("repeat: 'cron'") &&
    /if \(fields\.FREQ === 'CRON' && key !== 'repeat'\)\s*\{\s*return buildCronRrule\(fields, key, value, currentRrule\);/.test(scheduleRruleFieldsSrc),
  'the schedule editor must give CRON rules their own mode instead of the weekly fallback that silently rewrote them on save (issue #821)'
);
assert.ok(
  // The real markup is a runtime template literal inside the shared
  // FormScheduleRows component — the round-2 pin matched only the comment
  // anchors and stayed green with the whole row deleted (round-3 review),
  // so pin the construction itself plus the cron-mode row gate.
  /data-testid=\{`\$\{prefix\}-cron-expr`\}/.test(scheduledViewSource) &&
    /\{editor\.repeat === 'cron' && \(\(\) => \{/.test(scheduledViewSource) &&
    scheduledViewSource.includes("{ value: 'cron', label: scheduledCopy.repeatOptions.cron }"),
  'both schedule forms must expose the CRON expression row for cron-mode tasks'
);
assert.ok(
  /nextEditor\.repeat === 'cron' && cronExprInvalid\(nextEditor\.cronExpr\)/.test(scheduledViewSource) &&
    /createEditorValue\.repeat === 'cron' && cronExprInvalid\(createEditorValue\.cronExpr\)/.test(scheduledViewSource),
  'an in-progress invalid CRON expression must stay a local draft in the detail editor (every edit key, so a wheel rewrite cannot bounce a save) and block create submit'
);
assert.ok(
  scheduledViewSource.includes("detailCronEditor && detailCronEditor.repeat === 'cron' && cronExprInvalid(detailCronEditor.cronExpr)") &&
    scheduledViewSource.includes("createScheduleEditor && createScheduleEditor.repeat === 'cron' && cronExprInvalid(createScheduleEditor.cronExpr)"),
  'the detail save/run actions and the create submit button must stay disabled while a CRON draft is invalid'
);
assert.ok(
  /function scheduledTaskDraftCronReject\(rrule\)/.test(bridgeSharedHelpers) &&
    /const cronReject = scheduledTaskDraftCronReject\(lockedDraft\.rrule\);\s*if \(cronReject\) throw new Error\(cronReject\);/.test(bridgeSharedHelpers) &&
    (bridgeSharedHelpers.match(/scheduledTaskDraftCronReject: b\.scheduledTaskDraftCronReject/g) || []).length === 2,
  'chat auto-create must structurally reject out-of-subset CRON drafts before createScheduledTask runs, exported from both shared clusters (round-3 review M2)'
);
assert.ok(
  zhScheduledDict.includes("cron:'自定义计划'") &&
    zhScheduledDict.includes('cronExprHint') &&
    zhScheduledDict.includes('cronExprInvalid') &&
    enScheduledDict.includes("cron:'Custom'") &&
    enScheduledDict.includes('cronExprHint') &&
    enScheduledDict.includes('cronExprInvalid') &&
    jaScheduledDict.includes("cron:'カスタム'") &&
    jaScheduledDict.includes('cronExprHint') &&
    jaScheduledDict.includes('cronExprInvalid'),
  'the CRON repeat option and expression hints must exist in the zh/en/ja dictionaries'
);
assert.ok(
  scheduledTaskPromptRust.includes('每月 1 日 09:30：FREQ=CRON;EXPR=30 9 1 * *') &&
    scheduledTaskPromptRust.includes('分钟字段必须是固定值') &&
    scheduledTaskPromptRust.includes('rrule 只允许 FREQ 和 EXPR 两个字段') &&
    scheduledTaskPromptRust.includes('每月指定日期和时间'),
  'backend prompt must teach the monthly/CRON subset the gates accept (issue #821)'
);
assert.ok(
  scheduleRruleFieldsSrc.includes("function onceScheduleParts"),
  'the schedule editor must resolve once AT to the local wall clock instead of dropping stored UTC offsets'
);
assert.ok(
  indexHtml.includes("once:'一次性'"),
  'the zh dictionary must carry the once repeat option'
);
assert.ok(
  scheduledTaskPromptRust.includes("create_scheduled_task") &&
    scheduledTaskPromptRust.includes("schtasks") &&
    scheduledTaskPromptRust.includes("Windows Task Scheduler") &&
    scheduledTaskPromptRust.includes("cron") &&
    scheduledTaskPromptRust.includes("systemd timer") &&
    scheduledTaskPromptRust.includes("不支持分钟级") &&
    !scheduledTaskPromptRust.includes("FREQ=MINUTELY"),
  'backend prompt should forbid system schedulers and ask before unsupported minute-level schedules'
);
mustNotContain("每日项目状态提醒");
mustNotContain("每周资料整理提醒");
assert.ok(!scheduledViewSource.includes('>Templates<'), 'the obsolete Templates placeholder must not return');
mustNotContain("模板库会在后续接入");
mustNotContain('title="编辑"');
assert.strictEqual((scheduledTemplateSource.match(/rrule:\s*'FREQ=/g) || []).length, 4, 'the suggestion area should contain exactly four templates');
assert.strictEqual((scheduledTemplateSource.match(/mode:\s*'(?:agent|plan|yolo)'/g) || []).length, 0, 'templates should not expose a selectable execution mode');
assert.strictEqual((scheduledTemplateSource.match(/allowShell|trustMode/g) || []).length, 0, 'templates must not expose task-level permission settings');
assert.strictEqual((scheduledTemplateSource.match(/autoApprove/g) || []).length, 0, 'approval is fixed to YOLO in the backend; the frontend must not expose or send autoApprove');
assert.strictEqual((scheduledTemplateSource.match(/paused:\s*false/g) || []).length, 4, 'templates activate immediately: no workspace prerequisite remains');
assert.strictEqual((scheduledTemplateSource.match(/workspace|cwds/g) || []).length, 0, 'templates must not carry a workspace concept');
assert.ok(
  /name:\s*'每日早报'/.test(scheduledTemplateContentSource) &&
    /name:\s*'事项督办'/.test(scheduledTemplateContentSource) &&
    /name:\s*'工作周报'/.test(scheduledTemplateContentSource) &&
    /name:\s*'记忆整理'/.test(scheduledTemplateContentSource),
  'the suggestion area should use the office-oriented task names plus the memory organizer'
);
assert.ok(
  (scheduledTemplateContentSource.match(/不要扫描用户目录/g) || []).length === 3 &&
    /仅查询整理，不发送、审批或修改/.test(scheduledTemplateContentSource) &&
    /不要扫描用户目录或自动发送/.test(scheduledTemplateContentSource),
  'office templates should be source-driven, read-only, and independent of user directories'
);
assert.ok(
  (scheduledTemplateContentSource.match(/description:\s*'/g) || []).length === 4 &&
    /\{template\.description\}/.test(indexHtml) &&
    !/>\{template\.prompt\}<\/span>/.test(indexHtml),
  'suggestion cards should show concise descriptions instead of full execution prompts'
);
assert.ok(
  /name:\s*'每日早报'[\s\S]{0,500}重要新闻和行业动态[\s\S]{0,180}公司公告/.test(scheduledTemplateContentSource) &&
    !/name:\s*'每日早报'[\s\S]{0,500}今日会议|name:\s*'每日早报'[\s\S]{0,500}补充今日[^。']*待办/.test(scheduledTemplateContentSource),
  'the daily brief should own information awareness while action items remain in supervision'
);
assert.ok(
  !scheduledTasksRust.includes('requires a workspace') &&
    !scheduledTasksRust.includes('active_without_workspace'),
  'the backend workspace gate is gone: the shared workspace is assigned internally'
);
assert.ok(
  !scheduledTemplateSource.includes("id: 'project-health'") && !scheduledTemplateSource.includes("id: 'material-digest'"),
  'removed legacy templates must not return'
);
assert.ok(
  !/选定[^']*(项目|目录)/.test(scheduledTemplateContentSource) &&
    /待办|未完成/.test(scheduledTemplateContentSource) && /风险/.test(scheduledTemplateContentSource),
  'template prompts should not reference a selected project directory'
);
assert.ok(
  /function startTemplate\(template\)[\s\S]{0,900}setCreateForm\(\{[\s\S]{0,260}templateId:\s*template\.id/.test(indexHtml) &&
    /async function submitCustomTask\(event\)[\s\S]{0,1800}bridge\.scheduled\.createScheduledTask\([\s\S]{0,420}templateId:\s*createForm\.templateId \|\| undefined[\s\S]{0,420}mode:\s*'yolo'/.test(indexHtml) &&
    !/scheduled-detail-settings[\s\S]{0,1200}>权限</.test(indexHtml),
  'selecting a template should confirm through the second-level sheet and create with fixed Yolo mode and no permission UI'
);
assert.ok(
  /const visibleSuggestions\s*=\s*SCHEDULED_TASK_TEMPLATES/.test(indexHtml) &&
    !/const visibleSuggestions\s*=\s*SCHEDULED_TASK_TEMPLATES\.filter\([^;]*(realTasks|scheduledTasks|createdTemplateIds|task\.templateId)/.test(indexHtml) &&
    /visibleSuggestions\.map\(template/.test(indexHtml),
  'suggested templates should remain visible after users create matching scheduled tasks (only the memory-enabled gate may hide the memory organizer template)'
);
assert.ok(
  /scheduled-task-template-sources-v1/.test(tauriBridge) &&
    /(?:var|const|let) templateId = input && typeof input\.templateId === "string"/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS[^;]*templateId/.test(tauriBridge) &&
    /templateId:\s*template\.id/.test(indexHtml),
  'template source ids should persist in the frontend sidecar without leaking into the base automation request'
);
assert.ok(
  /kind:\s*'memory_organize'/.test(scheduledTemplateSource) &&
    /kind:\s*template\.kind \|\| undefined/.test(indexHtml) &&
    /kind:\s*createForm\.kind \|\| undefined/.test(indexHtml) &&
    /if \(kind\) backendInput\.kind = kind;/.test(tauriBridge) &&
    !/SCHEDULED_TASK_WRITABLE_FIELDS\s*=\s*\[[^\]]*["']kind["']/.test(tauriBridge),
  'the memory-organize template should pass task kind on create only; edit flows must never resend it'
);

function tick() {
  return new Promise(function (resolve) { setImmediate(resolve); });
}

function createAnimationFrameClock() {
  let nextId = 0;
  const callbacks = new Map();
  return {
    request: function (callback) {
      nextId += 1;
      callbacks.set(nextId, callback);
      return nextId;
    },
    cancel: function (id) { callbacks.delete(id); },
    pending: function () { return callbacks.size; },
    flush: function () {
      const batch = [...callbacks.values()];
      callbacks.clear();
      batch.forEach(function (callback) { callback(Date.now()); });
    },
  };
}


// Stalled-promise guard (self-review P1-5 / re-review #5): event-driven tests
// that await a guarded race (pre-registered chat:done listener / generation
// matching) hang forever once that regression fires — the harness's fake
// timers never drive the 25s fallback, and node --test then exits 0 with the
// regression live (verified with a minimal repro). Race the await against a
// REAL 5s timer so the "matching event must unlock" direction also fails
// loudly instead of stalling silently.
function withStallGuard(promise, label) {
  let timerId = null;
  const guard = new Promise(function (_, reject) {
    timerId = setTimeout(function () {
      reject(new Error("test stalled: " + label));
    }, 5000);
  });
  return Promise.race([promise, guard]).finally(function () { clearTimeout(timerId); });
}

function createBridgeHarness(sharedStorage, runtimeOptions) {
  runtimeOptions = runtimeOptions || {};
  const bridgeKind = runtimeOptions.bridgeKind === "web" ? "web" : "tauri";
  const listeners = Object.create(null);
  const windowListeners = Object.create(null);
  const dispatchedWindowEvents = [];
  const handlers = Object.create(null);
  const calls = [];
  const dialogCalls = [];
  let dialogResult = null;
  let createdSession = 0;
  let structuredCloneCalls = 0;
  const storageData = sharedStorage || Object.create(null);
  let webSupportedCommands = new Set(runtimeOptions.webSupportedCommands || []);
  let webCapabilitiesReady = runtimeOptions.webCapabilitiesReady !== false;
  let webConnectionState = Object.assign({ status: "connected", desktop_online: true }, runtimeOptions.webConnectionState || {});
  let webConnectionStateReader = null;
  const storage = {
    getItem: function (key) { return Object.prototype.hasOwnProperty.call(storageData, key) ? storageData[key] : null; },
    setItem: function (key, value) { storageData[key] = String(value); },
    removeItem: function (key) { delete storageData[key]; },
  };
  const document = {
    readyState: "loading",
    addEventListener: function () {},
  };

  function defaultInvoke(cmd, args) {
    if (cmd === "load_session") {
      return {
        metadata: { id: args.id, title: args.id.indexOf("sched-") === 0 ? "Scheduled run" : "New chat" },
        transcript_revision: "rev-0",
        messages: [],
        artifacts: [],
      };
    }
    if (cmd === "create_session") {
      createdSession += 1;
      return { id: "chat-created-" + createdSession, title: "New chat" };
    }
    if (cmd === "list_models") {
      return {
        models: [{ id: "model-active", model: "/wire-active" }],
        active_model_id: "model-active",
      };
    }
    if (cmd === "list_sessions" || cmd === "web_access_list_sessions" ||
        cmd === "list_archived_sessions" || cmd === "web_access_list_archived_sessions" ||
        cmd === "list_personas" ||
        cmd === "get_session_persona_events" || cmd === "get_session_pinvou_reviews" ||
        cmd === "get_session_timeline" ||
        cmd === "list_workspace_files" || cmd === "list_scheduled_task_runs" ||
        cmd === "list_scheduled_runs") return [];
    if (cmd === "get_mode_state") return { mode: "yolo" };
    if (cmd === "get_memory_overview") return {};
    if (cmd === "session_mounted_collections_snapshot") return { revision: 0, collections: [] };
    if (cmd === "session_mounted_collections") return [];
    if (cmd === "session_mounted_collection" || cmd === "get_active_persona" ||
        cmd === "find_resumable_run" || cmd === "check_for_update") return null;
    if (cmd === "get_settings") return { theme: "genesis", language: "zh-Hans" };
    if (cmd === "get_backend_status") return {};
    if (cmd === "scheduled_task_chat_prompt") return "scheduled guide";
    if (cmd === "read_scheduled_task") return { id: args.id, name: args.id };
    if (cmd === "create_scheduled_task") {
      return Object.assign({ id: "automation-created" }, args.input || {});
    }
    if (cmd === "set_scheduled_task_pinned") {
      return { id: args.id, name: args.id, pinned: !!args.pinned, pinnedAt: args.pinned ? "2026-07-15T10:00:00Z" : null };
    }
    return null;
  }

  function invoke(cmd, args) {
    calls.push({ cmd, args: args || null });
    try {
      let handler = handlers[cmd];
      if (!handler && cmd === "web_access_list_sessions") handler = handlers.list_sessions;
      if (!handler && cmd === "web_access_list_archived_sessions") {
        handler = handlers.list_archived_sessions;
      }
      if (handler) return Promise.resolve(handler(args || {}));
      if (cmd === "web_access_load_session_chunk") {
        const saved = handlers.load_session
          ? handlers.load_session({ id: args.id })
          : defaultInvoke("load_session", { id: args.id });
        const encoded = Buffer.from(JSON.stringify(saved), "utf8");
        const offset = Number(args.offset || 0);
        return Promise.resolve({
          download_id: args.downloadId || args.requestedDownloadId || "test-download-" + args.id,
          offset,
          total: encoded.length,
          data_base64: encoded.subarray(offset).toString("base64"),
          eof: true,
        });
      }
      return Promise.resolve(defaultInvoke(cmd, args || {}));
    } catch (error) {
      return Promise.reject(error);
    }
  }

  const window = {
    __TAURI__: {
      core: { invoke },
      event: {
        listen: function (name, fn) {
          if (!listeners[name]) listeners[name] = [];
          listeners[name].push(fn);
          return Promise.resolve(function () {});
        },
      },
      dialog: {
        open: function (options) {
          dialogCalls.push(options || {});
          return Promise.resolve(dialogResult);
        },
      },
    },
    addEventListener: function (name, listener) {
      if (!windowListeners[name]) windowListeners[name] = [];
      windowListeners[name].push(listener);
    },
    removeEventListener: function (name, listener) {
      windowListeners[name] = (windowListeners[name] || []).filter(function (candidate) {
        return candidate !== listener;
      });
    },
    dispatchEvent: function (event) {
      dispatchedWindowEvents.push(event);
      [...(windowListeners[event.type] || [])].forEach(function (listener) { listener(event); });
      return true;
    },
    localStorage: storage,
    sessionStorage: storage,
    location: { search: "" },
    atob: function (value) { return Buffer.from(String(value), "base64").toString("binary"); },
    btoa: function (value) { return Buffer.from(String(value), "binary").toString("base64"); },
    requestAnimationFrame: runtimeOptions.requestAnimationFrame,
    cancelAnimationFrame: runtimeOptions.cancelAnimationFrame,
  };
  if (bridgeKind === "web") {
    window.PinvouPlatform = {
      kind: "web",
      isWeb: true,
      capabilities: {},
      can: function () { return false; },
      canInvoke: function (command) { return webCapabilitiesReady && webSupportedCommands.has(command); },
      areInvokeCapabilitiesReady: function () { return webCapabilitiesReady; },
      getConnectionState: function () {
        return webConnectionStateReader ? webConnectionStateReader(webConnectionState) : webConnectionState;
      },
    };
  }
  window.window = window;
  window.document = document;
  function CustomEvent(type, init) {
    this.type = type;
    this.detail = init && init.detail;
  }
  window.CustomEvent = CustomEvent;
  const context = {
    window,
    document,
    localStorage: storage,
    sessionStorage: storage,
    CustomEvent,
    console: { log: function () {}, warn: function () {}, error: function (m) { hostConsole.error(m); } },
    setTimeout: runtimeOptions.setTimeout || setTimeout,
    clearTimeout: runtimeOptions.clearTimeout || clearTimeout,
    setInterval: function () { return 0; },
    clearInterval: function () {},
    structuredClone: function (value) {
      structuredCloneCalls += 1;
      return JSON.parse(JSON.stringify(value));
    },
    TextDecoder,
    Uint8Array,
  };
  vm.runInNewContext(
    bridgeKind === "web" ? webBridge : tauriBridge,
    context,
    { filename: bridgeKind + "-bridge.js" }
  );

  const rawBridge = window.TauriBridge;
  const featureSurface = window.__PINVOU_TEST_FEATURE_SURFACE__ || {};
  const bridge = bridgeKind === "web" ? {
    lifecycle: { init: rawBridge.init },
    sessions: {
      switchToSession: function (id) { return rawBridge.switchToSession(id); },
      createNewSession: function () { return rawBridge.createNewSession(); },
    },
    chat: {
      sendMessage: function (text, meta) { return rawBridge.sendMessage(text, meta); },
      getComposerDraft: rawBridge.getComposerDraft,
      setComposerDraft: rawBridge.setComposerDraft,
      sendMessageToSession: function (sid, text, meta) { return rawBridge.sendMessageToSession(sid, text, meta); },
      prioritizeQueued: function (sid, id) { return rawBridge.prioritizeQueued(sid, id); },
      editQueued: function (sid, id, text) { return rawBridge.editQueued(sid, id, text); },
    },
    interaction: {
      editLastTurn: function (text) { return rawBridge.editLastTurn(text); },
      planStuckReplan: rawBridge.planStuckReplan,
      syncModeState: rawBridge.syncModeState,
      summonPinvou: rawBridge.summonPinvou,
      resolvePinvouReview: rawBridge.resolvePinvouReview,
    },
    attachments: {
      addAttachmentByPath: function (path) { return rawBridge.addAttachmentByPath(path); },
    },
    scheduled: {
      openScheduledRunChat: function (run, task) { return rawBridge.openScheduledRunChat(run, task); },
    },
    state: {
      get: function () { return rawBridge.getState(); },
      getMany: function () { return rawBridge.getState(); },
      subscribe: function (_domain, callback) { return rawBridge.subscribe(callback); },
      subscribeMany: function (_domains, callback) { return rawBridge.subscribe(callback); },
    },
  } : {
    // Flat facade plus the feature methods that are no longer assembled onto
    // it (dead-code cleanup) but are still exercised by these tests through
    // the captured feature surface — same implementations the facade used to
    // forward to.
    ...rawBridge,
    chat: {
      ...rawBridge.chat,
      interruptAndSend: function (sid, text, displayText, attachments, meta, restrictTools) {
        return featureSurface.chat.interruptAndSend(sid, text, displayText, attachments, meta, restrictTools);
      },
    },
    scheduled: {
      ...rawBridge.scheduled,
      readScheduledTask: function (id) { return featureSurface.scheduled.readScheduledTask(id); },
      loadScheduledTaskRuns: function (id, limit) { return featureSurface.scheduled.loadScheduledTaskRuns(id, limit); },
    },
    attachments: {
      ...rawBridge.attachments,
      addAttachmentByPath: function (path) { return featureSurface.artifacts.addAttachmentByPath(path); },
    },
  };

  return {
    bridge,
    bridgeKind,
    handlers,
    calls,
    storageData,
    dialogCalls,
    desktopChatBuffer: function (sid) {
      return window.__PINVOU_TEST_FEATURE_CONTEXTS__.chat.sessionStates[sid];
    },
    getStructuredCloneCalls: function () { return structuredCloneCalls; },
    getWindowEvents: function (type) {
      return dispatchedWindowEvents.filter(function (event) { return !type || event.type === type; });
    },
    setDialogResult: function (value) { dialogResult = value; },
    emit: function (name, payload) {
      assert.ok(listeners[name] && listeners[name].length, "expected listener " + name);
      const event = { payload: payload || {} };
      return Promise.all(listeners[name].map(function (listener) { return listener(event); }));
    },
    setWebCapabilities: function (commands) {
      webSupportedCommands = new Set(commands || []);
      webCapabilitiesReady = true;
      window.dispatchEvent({
        type: "pinvou:web-capabilities",
        detail: { commands: [...webSupportedCommands], events: [] },
      });
    },
    setWebConnection: function (state) {
      webConnectionState = Object.assign({}, webConnectionState, state || {});
      window.dispatchEvent({ type: "pinvou:web-connection", detail: webConnectionState });
    },
    setWebConnectionStateReader: function (reader) {
      webConnectionStateReader = typeof reader === "function" ? reader : null;
    },
  };
}

async function interruptedWebSessionDownloadReleasesItsLease() {
  const sharedStorage = Object.create(null);
  const harness = createBridgeHarness(sharedStorage, {
    bridgeKind: "web",
    webSupportedCommands: ["web_access_cancel_session_download"],
  });
  const sessionId = "chat-download-cancel";
  const saved = {
    metadata: { id: sessionId, title: "Download cancel", message_count: 0 },
    messages: [],
    artifacts: [],
  };
  const encoded = Buffer.from(JSON.stringify(saved), "utf8");
  let chunkCalls = 0;
  let interruptedDownloadId = "";
  harness.handlers.web_access_load_session_chunk = function (args) {
    chunkCalls += 1;
    if (chunkCalls === 1) {
      interruptedDownloadId = args.requestedDownloadId;
      assert.ok(interruptedDownloadId && interruptedDownloadId.indexOf("download_web_") === 0);
      const first = encoded.subarray(0, Math.max(1, Math.floor(encoded.length / 2)));
      return {
        download_id: interruptedDownloadId,
        offset: 0,
        total: encoded.length,
        data_base64: first.toString("base64"),
        eof: false,
      };
    }
    if (chunkCalls === 2) {
      harness.setWebConnection({ status: "desktop_offline", desktop_online: false });
      throw new Error("relay connection dropped");
    }
    return {
      download_id: args.requestedDownloadId,
      offset: 0,
      total: encoded.length,
      data_base64: encoded.toString("base64"),
      eof: true,
    };
  };
  let cancelCalls = 0;
  harness.handlers.web_access_cancel_session_download = function (args) {
    cancelCalls += 1;
    assert.strictEqual(args.id, sessionId);
    assert.strictEqual(args.downloadId, interruptedDownloadId);
    if (cancelCalls === 1) throw new Error("relay still disconnected");
    return true;
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), false);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "web_access_cancel_session_download"; }).length,
    1,
    "an interrupted chunk transfer must attempt to release its desktop lease immediately"
  );
  assert.ok(sharedStorage["pinvou.web_session_download_leases.v1"],
    "a failed cancellation must remain durable for the reconnect attempt");
  harness.setWebConnection({ status: "connected", desktop_online: true });
  await tick();
  await tick();
  assert.strictEqual(cancelCalls, 2, "the connection event must retry the abandoned lease cancellation");
  assert.strictEqual(sharedStorage["pinvou.web_session_download_leases.v1"], undefined);
  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);

  sharedStorage["pinvou.web_session_download_leases.v1"] = JSON.stringify([{
    download_id: "download_reload_12345678",
    session_id: "chat-download-reload",
  }]);
  const reloaded = createBridgeHarness(sharedStorage, {
    bridgeKind: "web",
    webSupportedCommands: ["web_access_cancel_session_download"],
  });
  reloaded.handlers.web_access_cancel_session_download = function () { return false; };
  assert.strictEqual(await reloaded.bridge.sessions.switchToSession("chat-download-reload"), true);
  const transferCalls = reloaded.calls.filter(function (call) {
    return call.cmd === "web_access_cancel_session_download" || call.cmd === "web_access_load_session_chunk";
  });
  assert.deepStrictEqual(
    transferCalls.slice(0, 2).map(function (call) { return call.cmd; }),
    ["web_access_cancel_session_download", "web_access_load_session_chunk"],
    "a page reload must cancel its persisted abandoned lease before opening a replacement download"
  );
  assert.strictEqual(sharedStorage["pinvou.web_session_download_leases.v1"], undefined);
}

async function mismatchedEchoedDownloadIdCancelsBothLeases() {
  const sharedStorage = Object.create(null);
  const harness = createBridgeHarness(sharedStorage, {
    bridgeKind: "web",
    webSupportedCommands: ["web_access_cancel_session_download"],
  });
  const sessionId = "chat-download-id-mismatch";
  let requestedId = "";
  const echoedId = "download_server_ignored_requested";
  harness.handlers.web_access_load_session_chunk = function (args) {
    requestedId = args.requestedDownloadId;
    const encoded = Buffer.from(JSON.stringify({
      metadata: { id: sessionId, title: "Mismatch", message_count: 0 },
      messages: [],
      artifacts: [],
    }), "utf8");
    return {
      download_id: echoedId,
      offset: 0,
      total: encoded.length,
      data_base64: encoded.toString("base64"),
      eof: true,
    };
  };
  const cancelled = [];
  harness.handlers.web_access_cancel_session_download = function (args) {
    cancelled.push(args.downloadId);
    assert.strictEqual(args.id, sessionId);
    return true;
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), false);
  assert.ok(requestedId && requestedId !== echoedId);
  assert.deepStrictEqual(cancelled.sort(), [requestedId, echoedId].sort(), // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic order of a string array is exactly the assertion's expectation
    "a protocol mismatch must release both the requested and desktop-echoed leases");
  assert.strictEqual(sharedStorage["pinvou.web_session_download_leases.v1"], undefined);
}

async function lostFirstWebSessionChunkStillHasCancellableLease() {
  const sharedStorage = Object.create(null);
  const harness = createBridgeHarness(sharedStorage, {
    bridgeKind: "web",
    webSupportedCommands: ["web_access_cancel_session_download"],
  });
  const sessionId = "chat-download-first-response-lost";
  let requestedId = "";
  let loadCalls = 0;
  harness.handlers.web_access_load_session_chunk = function (args) {
    loadCalls += 1;
    if (loadCalls === 1) {
      requestedId = args.requestedDownloadId;
      throw new Error("first Relay response was lost");
    }
    const saved = {
      metadata: { id: sessionId, title: "Recovered", message_count: 0 },
      messages: [],
      artifacts: [],
    };
    const encoded = Buffer.from(JSON.stringify(saved), "utf8");
    return {
      download_id: args.requestedDownloadId,
      offset: 0,
      total: encoded.length,
      data_base64: encoded.toString("base64"),
      eof: true,
    };
  };
  let cancelCalls = 0;
  harness.handlers.web_access_cancel_session_download = function (args) {
    cancelCalls += 1;
    assert.strictEqual(args.downloadId, requestedId);
    if (cancelCalls === 1) throw new Error("connection unavailable for cancellation");
    return true;
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), false);
  assert.ok(requestedId, "the browser must choose and persist the lease id before the first RPC");
  assert.ok(sharedStorage["pinvou.web_session_download_leases.v1"]);
  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
  assert.strictEqual(cancelCalls, 2);
  assert.strictEqual(sharedStorage["pinvou.web_session_download_leases.v1"], undefined);
}

async function subscriptionSnapshotsAvoidTranscriptDeepClone() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const chatUpdates = [];
  const combinedUpdates = [];
  const unsubscribeChat = bridge.state.subscribe("chat", function (snapshot) {
    chatUpdates.push(snapshot);
  });
  const unsubscribeCombined = bridge.state.subscribeMany(["sessions", "chat"], function (snapshot) {
    combinedUpdates.push(snapshot);
  });
  const cloneCallsBeforeNotify = harness.getStructuredCloneCalls();

  await bridge.sessions.createNewSession();

  assert.strictEqual(chatUpdates.length, 1, "one bridge notification should publish one chat subscription update");
  assert.strictEqual(combinedUpdates.length, 1, "one bridge notification should publish one combined subscription update");
  assert.strictEqual(
    harness.getStructuredCloneCalls(),
    cloneCallsBeforeNotify,
    "subscription notifications must not deep-clone the transcript"
  );
  assert.ok(Object.isFrozen(chatUpdates[0]) && Object.isFrozen(combinedUpdates[0]),
    "subscription envelopes should be read-only");

  assert.throws(function () {
    chatUpdates[0].chatItems.push({ type: "system", text: "subscriber-only" });
  }, /not extensible|read only|frozen/i, "subscription array containers should be read-only");
  assert.strictEqual(bridge.state.get("chat").chatItems.length, 0,
    "subscription array containers must not mutate bridge state");
  const detached = bridge.state.get("chat");
  detached.thinking.active = true;
  assert.strictEqual(bridge.state.get("chat").thinking.active, false,
    "get/getMany must retain their defensive deep-copy contract");

  unsubscribeChat();
  unsubscribeCombined();
}

async function reentrantSubscriptionNotificationsStayOrdered() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const firstOrder = [];
  const secondOrder = [];
  const unsubscribeFirst = bridge.state.subscribe("chat", function (snapshot) {
    const text = snapshot.composerPrefill.text;
    firstOrder.push(text);
    if (text === "outer") bridge.chat.prefillComposer("nested");
  });
  const unsubscribeSecond = bridge.state.subscribe("chat", function (snapshot) {
    secondOrder.push(snapshot.composerPrefill.text);
  });

  bridge.chat.prefillComposer("outer");
  assert.deepStrictEqual(firstOrder, ["outer", "nested"], "the first subscriber should receive queued revisions in order");
  assert.deepStrictEqual(secondOrder, ["outer", "nested"], "a later subscriber must not observe nested before outer");
  assert.strictEqual(bridge.state.get("chat").composerPrefill.text, "nested");
  unsubscribeFirst();
  unsubscribeSecond();

  const membershipHarness = createBridgeHarness();
  const membershipBridge = membershipHarness.bridge;
  const membershipFirst = [];
  const membershipSecond = [];
  const membershipAdded = [];
  // eslint-disable-next-line prefer-const -- kept for the test stub / post-declaration assignment
  let unsubscribeMembershipSecond;
  let unsubscribeAdded = function () {};
  const unsubscribeMembershipFirst = membershipBridge.state.subscribe("chat", function (snapshot) {
    const text = snapshot.composerPrefill.text;
    membershipFirst.push(text);
    if (text === "membership-outer") {
      unsubscribeMembershipSecond();
      unsubscribeAdded = membershipBridge.state.subscribe("chat", function (next) {
        membershipAdded.push(next.composerPrefill.text);
      });
      membershipBridge.chat.prefillComposer("membership-nested");
    }
  });
  unsubscribeMembershipSecond = membershipBridge.state.subscribe("chat", function (snapshot) {
    membershipSecond.push(snapshot.composerPrefill.text);
  });

  membershipBridge.chat.prefillComposer("membership-outer");
  assert.deepStrictEqual(membershipFirst, ["membership-outer", "membership-nested"]);
  assert.deepStrictEqual(membershipSecond, ["membership-outer"],
    "unsubscribe during a round should apply only to rounds queued afterwards");
  assert.deepStrictEqual(membershipAdded, ["membership-nested"],
    "subscribe during a round should apply only to rounds queued afterwards");
  unsubscribeMembershipFirst();
  unsubscribeAdded();

  const errorHarness = createBridgeHarness();
  const errorBridge = errorHarness.bridge;
  const interruptedSecond = [];
  const unsubscribeThrowing = errorBridge.state.subscribe("chat", function (snapshot) {
    if (snapshot.composerPrefill.text === "error-outer") {
      errorBridge.chat.prefillComposer("discarded-nested");
      throw new Error("subscriber failed");
    }
  });
  const unsubscribeInterruptedSecond = errorBridge.state.subscribe("chat", function (snapshot) {
    interruptedSecond.push(snapshot.composerPrefill.text);
  });
  assert.throws(function () { errorBridge.chat.prefillComposer("error-outer"); }, /subscriber failed/,
    "subscriber errors should retain their synchronous propagation behavior");
  assert.deepStrictEqual(interruptedSecond, [], "a callback error should interrupt the current subscriber round");
  unsubscribeThrowing();
  unsubscribeInterruptedSecond();

  const recovered = [];
  const unsubscribeRecovered = errorBridge.state.subscribe("chat", function (snapshot) {
    recovered.push(snapshot.composerPrefill.text);
  });
  errorBridge.chat.prefillComposer("recovered");
  assert.deepStrictEqual(recovered, ["recovered"],
    "queued revisions from an interrupted callback must be discarded before the next notification");
  unsubscribeRecovered();
}

async function persistentSubscriptionSnapshotsPreserveJsonEdges() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const snapshots = [];
  let negativeZero = true;
  function settingsResult() {
    const result = JSON.parse('{"language":"en","__proto__":{"marker":"own-value"}}');
    Object.defineProperty(result, "nan", { enumerable: true, value: NaN, writable: true });
    result.zero = negativeZero ? -0 : 0;
    return result;
  }
  harness.handlers.update_settings = settingsResult;
  harness.handlers.get_effective_model_config = function () { return null; };
  const unsubscribe = bridge.state.subscribe("settings", function (snapshot) { snapshots.push(snapshot); });

  assert.strictEqual(await bridge.settings.saveSettings({ language: "en" }), true);
  assert.ok(snapshots.length >= 2, "settings save should publish its effective-model and saved revisions");
  const first = snapshots[0];
  const repeated = snapshots[1];
  assert.ok(Object.prototype.hasOwnProperty.call(first.settings, "__proto__"));
  assert.strictEqual(first.settings["__proto__"].marker, "own-value");
  assert.strictEqual(Object.getPrototypeOf(first.settings), Object.getPrototypeOf(first),
    "snapshots with own __proto__ data must retain the default object prototype");
  assert.strictEqual(Object.getPrototypeOf(first.settings).marker, undefined, "snapshot prototypes must not be polluted");
  assert.strictEqual(first.settings, repeated.settings, "Object.is should reuse an unchanged subtree containing NaN");
  assert.ok(Number.isNaN(first.settings.nan));
  assert.ok(Object.is(first.settings.zero, -0));

  negativeZero = false;
  assert.strictEqual(await bridge.settings.saveSettings({ language: "en" }), true);
  const changed = snapshots[snapshots.length - 1];
  assert.notStrictEqual(changed.settings, repeated.settings, "Object.is should distinguish -0 from +0");
  assert.ok(Object.is(changed.settings.zero, 0));
  assert.ok(Object.prototype.hasOwnProperty.call(changed.settings, "__proto__"),
    "copy-on-write updates must retain an existing own __proto__ value");
  assert.strictEqual(changed.settings["__proto__"].marker, "own-value");
  assert.strictEqual(Object.getPrototypeOf(changed.settings).marker, undefined,
    "copy-on-write updates must not route __proto__ through the prototype setter");
  unsubscribe();
}

async function persistentSubscriptionSnapshotsRejectUnsupportedValues() {
  async function rejects(result, pattern) {
    const harness = createBridgeHarness();
    harness.handlers.ingest_file = function () { return result; };
    const unsubscribe = harness.bridge.state.subscribe("chat", function () {});
    await assert.rejects(harness.bridge.attachments.addAttachmentByPath("C:\\snapshot-edge.txt"), pattern);
    unsubscribe();
  }
  await rejects(new Date(0), /only supports arrays and plain objects/);
  const cyclic = { value: "cycle" };
  cyclic.self = cyclic;
  await rejects(cyclic, /must not contain cycles/);
}

async function longSessionStreamingCoalescesNotifications(bridgeKind) {
  const frameClock = createAnimationFrameClock();
  const harness = createBridgeHarness(null, {
    bridgeKind,
    requestAnimationFrame: frameClock.request,
    cancelAnimationFrame: frameClock.cancel,
  });
  const bridge = harness.bridge;
  const sessionId = "chat-long-stream-" + bridgeKind;
  const messages = [
    {
      role: "assistant",
      content: [{
        type: "tool_use",
        id: "tool-stable-history",
        name: "shell",
        input: { command: "echo stable", options: { cwd: "history", environment: { MODE: "test" } } },
      }],
    },
    {
      role: "user",
      content: [{ type: "tool_result", tool_use_id: "tool-stable-history", content: "stable output" }],
    },
  ];
  for (let index = messages.length; index < 469; index++) {
    messages.push({
      role: index % 2 === 0 ? "user" : "assistant",
      content: [{ type: "text", text: "history-" + index + "-" + "x".repeat(1024) }],
    });
  }
  harness.handlers.load_session = function () {
    return {
      metadata: { id: sessionId, title: "Long stream", message_count: messages.length },
      messages,
      artifacts: [],
    };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);

  const snapshots = [];
  const secondSubscriberSnapshots = [];
  const unsubscribe = bridge.state.subscribeMany(["sessions", "chat"], function (snapshot) {
    snapshots.push(snapshot);
  });
  const unsubscribeSecond = bridge.state.subscribe("chat", function (snapshot) {
    secondSubscriberSnapshots.push(snapshot);
  });
  const cloneCallsBeforeStream = harness.getStructuredCloneCalls();
  harness.emit("chat:turn_started", { session_id: sessionId });
  harness.emit("chat:delta", { session_id: sessionId, text: "abcd" });

  const firstDeltaSnapshot = snapshots[1];
  const firstDeltaItem = firstDeltaSnapshot.chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop();
  assert.strictEqual(firstDeltaItem.text, "abcd", bridgeKind + ": first delta must publish synchronously");
  assert.ok(Object.isFrozen(firstDeltaItem), bridgeKind + ": nested subscription items should be immutable");
  assert.strictEqual(Reflect.set(firstDeltaItem, "text", "subscriber-only"), false,
    bridgeKind + ": a subscriber must not mutate a nested item");
  assert.strictEqual(secondSubscriberSnapshots[1].chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop().text, "abcd", bridgeKind + ": subscribers must share immutable content");
  assert.strictEqual(bridge.state.get("chat").chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop().text, "abcd", bridgeKind + ": subscription mutation must not affect bridge state");
  assert.strictEqual(harness.getStructuredCloneCalls(), cloneCallsBeforeStream + 1,
    bridgeKind + ": explicit state.get must retain its defensive deep copy");
  const cloneCallsAfterDefensiveRead = harness.getStructuredCloneCalls();

  harness.emit("chat:delta", { session_id: sessionId, text: "abcd" });
  assert.strictEqual(firstDeltaItem.text, "abcd", bridgeKind + ": an older snapshot must remain stable");
  assert.strictEqual(snapshots.length, 2, bridgeKind + ": a second delta in the frame must be coalesced");
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": one paint callback should be pending");
  frameClock.flush();
  assert.strictEqual(snapshots.length, 3, bridgeKind + ": the frame must publish one accumulated snapshot");
  assert.strictEqual(snapshots[2].chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop().text, "abcdabcd", bridgeKind + ": the frame snapshot must contain every character");

  const loopStarted = process.hrtime.bigint();
  for (let delta = 2; delta < 1000; delta++) {
    harness.emit("chat:delta", { session_id: sessionId, text: "abcd" });
  }
  const loopElapsedMs = Number(process.hrtime.bigint() - loopStarted) / 1e6;
  assert.strictEqual(snapshots.length, 3, bridgeKind + ": one frame must not publish intermediate deltas");
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": a burst must keep one frame callback");
  frameClock.flush();

  assert.strictEqual(snapshots.length, 4, bridgeKind + ": 998 deltas must collapse into one frame snapshot");
  assert.strictEqual(secondSubscriberSnapshots.length, 4,
    bridgeKind + ": subscribers must observe identical publication rounds");
  if (process.env.PINVOU_STREAM_PERF_REPORT === "1") {
    console.log(JSON.stringify({
      bridge: bridgeKind,
      measuredDeltas: 998,
      subscribers: 2,
      notificationRounds: snapshots.length - 1,
      deltaLoopMs: loopElapsedMs,
    }));
  }
  assert.strictEqual(harness.getStructuredCloneCalls(), cloneCallsAfterDefensiveRead,
    bridgeKind + ": streaming subscriptions must not defensively deep-clone history");

  const stableMessages = snapshots[0].messages;
  const stableHistoryMessage = stableMessages[0];
  const stableHistoryContent = stableHistoryMessage.content;
  const stableHistoryBlock = stableHistoryContent[0];
  const stableToolItem = snapshots[0].chatItems.find(function (item) {
    return item.type === "tool" && item.toolId === "tool-stable-history";
  });
  assert.ok(stableToolItem, bridgeKind + ": fixture should expose a historical tool item");
  snapshots.forEach(function (snapshot, frame) {
    const secondSnapshot = secondSubscriberSnapshots[frame];
    const toolItem = snapshot.chatItems.find(function (item) {
      return item.type === "tool" && item.toolId === "tool-stable-history";
    });
    assert.strictEqual(snapshot.messages, stableMessages, bridgeKind + ": unchanged message arrays must be shared");
    assert.strictEqual(snapshot.messages[0], stableHistoryMessage, bridgeKind + ": unchanged messages must be shared");
    assert.strictEqual(snapshot.messages[0].content, stableHistoryContent, bridgeKind + ": content arrays must be shared");
    assert.strictEqual(snapshot.messages[0].content[0], stableHistoryBlock, bridgeKind + ": blocks must be shared");
    assert.strictEqual(toolItem, stableToolItem, bridgeKind + ": unchanged tool items must be shared");
    assert.strictEqual(secondSnapshot.messages, snapshot.messages,
      bridgeKind + ": same-round subscribers must share the messages subtree");
    assert.strictEqual(secondSnapshot.chatItems, snapshot.chatItems,
      bridgeKind + ": same-round subscribers must share the chatItems subtree");
  });

  function streamingItemAt(frame) {
    return snapshots[frame].chatItems.filter(function (item) {
      return item.type === "assistant" && item.streaming;
    }).pop();
  }
  // Structural sharing must extend to the streaming item itself: every
  // publication carries a fresh reference, never an in-place mutation that
  // would corrupt an earlier subscriber's snapshot.
  for (let frame = 1; frame < snapshots.length; frame++) {
    assert.notStrictEqual(streamingItemAt(frame), streamingItemAt(frame - 1),
      bridgeKind + ": each publication must carry a new streaming item reference");
  }
  assert.strictEqual(streamingItemAt(1).text, "abcd", bridgeKind + ": first frame must remain stable");
  assert.strictEqual(streamingItemAt(2).text, "abcdabcd", bridgeKind + ": second frame must remain stable");
  assert.strictEqual(streamingItemAt(3).text.length, 4000, bridgeKind + ": final frame must be complete");
  assert.strictEqual(bridge.state.get("chat").chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop().text.length, 4000, bridgeKind + ": live state must retain all text");

  // A semantic boundary publishes accumulated text immediately and cancels the
  // scheduled frame, so a later paint cannot duplicate or reorder the update.
  harness.emit("chat:delta", { session_id: sessionId, text: "tail" });
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": tail delta should schedule a frame");
  harness.emit("chat:reasoning_start", { session_id: sessionId, index: 0 });
  const boundaryCount = snapshots.length;
  assert.strictEqual(frameClock.pending(), 0, bridgeKind + ": reasoning boundary must cancel the pending frame");
  assert.ok(snapshots.at(-1).chatItems.some(function (item) {
    return item.type === "assistant" && item.text.length === 4004 && item.streaming === false;
  }), bridgeKind + ": boundary snapshot must include the complete assistant tail");
  frameClock.flush();
  assert.strictEqual(snapshots.length, boundaryCount, bridgeKind + ": cancelled frame must not publish later");

  // Tool transitions, input cards, and cancellation are user-visible semantic
  // boundaries. Each must publish the accumulated stream synchronously and
  // leave no delayed frame that can replay stale state.
  harness.emit("chat:delta", { session_id: sessionId, text: "after" });
  harness.emit("chat:delta", { session_id: sessionId, text: "-tool" });
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": pre-tool tail should be pending");
  harness.emit("chat:tool_start", {
    session_id: sessionId,
    id: "stream-boundary-tool",
    name: "read_file",
    args: { path: "README.md" },
  });
  assert.strictEqual(frameClock.pending(), 0, bridgeKind + ": tool start must flush the pending stream frame");
  assert.ok(snapshots.at(-1).chatItems.some(function (item) {
    return item.type === "tool" && item.toolId === "stream-boundary-tool" && item.state === "running";
  }), bridgeKind + ": tool boundary snapshot must contain the running tool card");
  assert.ok(snapshots.at(-1).chatItems.some(function (item) {
    return item.type === "assistant" && item.text === "after-tool" &&
      String(item.html || "").includes("after-tool") && item.streaming === false;
  }), bridgeKind + ": tool boundary must synchronously render the complete assistant tail");

  harness.emit("chat:delta", { session_id: sessionId, text: "after-tool" });
  harness.emit("chat:delta", { session_id: sessionId, text: "-input" });
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": pre-input tail should be pending");
  harness.emit("chat:user_input_required", {
    session_id: sessionId,
    id: "stream-boundary-input",
    questions: [{
      header: "Choice",
      id: "choice",
      question: "Continue?",
      options: [{ label: "Yes", description: "Continue" }],
    }],
  });
  assert.strictEqual(frameClock.pending(), 0, bridgeKind + ": user input must flush the pending stream frame");
  assert.ok(snapshots.at(-1).chatItems.some(function (item) {
    return item.type === "user_input" && item.toolCallId === "stream-boundary-input";
  }), bridgeKind + ": input boundary snapshot must contain the active question card");

  harness.emit("chat:delta", { session_id: sessionId, text: "-cancel-tail" });
  assert.strictEqual(frameClock.pending(), 1, bridgeKind + ": pre-cancel tail should be pending");
  harness.emit("chat:done", { session_id: sessionId, status: "Cancelled" });
  assert.strictEqual(frameClock.pending(), 0, bridgeKind + ": cancellation must flush the pending stream frame");
  assert.strictEqual(bridge.state.get("chat").busy, false, bridgeKind + ": cancellation must settle busy state");
  assert.ok(bridge.state.get("chat").chatItems.some(function (item) {
    return item.type === "assistant" && String(item.html || "").includes("cancel-tail");
  }), bridgeKind + ": cancellation must synchronously render the final text");
  const cancelledBoundaryCount = snapshots.length;
  frameClock.flush();
  assert.strictEqual(snapshots.length, cancelledBoundaryCount,
    bridgeKind + ": cancellation must not leave a delayed duplicate publication");

  unsubscribe();
  unsubscribeSecond();
}

async function streamNotificationTimerFallback(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-stream-timer-" + bridgeKind;
  harness.handlers.load_session = function () {
    return { metadata: { id: sessionId, title: "Timer fallback" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);
  const snapshots = [];
  const unsubscribe = bridge.state.subscribe("chat", function (snapshot) { snapshots.push(snapshot); });
  harness.emit("chat:turn_started", { session_id: sessionId });
  harness.emit("chat:delta", { session_id: sessionId, text: "first" });
  harness.emit("chat:delta", { session_id: sessionId, text: "-second" });
  assert.strictEqual(snapshots.length, 2, bridgeKind + ": second delta should wait for the fallback timer");
  await new Promise(function (resolve) { setTimeout(resolve, 100); });
  assert.strictEqual(snapshots.length, 3, bridgeKind + ": hidden/throttled fallback must publish once within 32ms");
  assert.strictEqual(snapshots.at(-1).chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop().text, "first-second", bridgeKind + ": timer fallback must publish the complete text");
  unsubscribe();
}

// Regression anchor (stream coalescing review): a background session's first stream
// delta hit scheduleStreamNotify's immediate branch while the background
// working set was still suppressing notifications — the delta was swallowed
// and no fallback frame was scheduled, so a single-delta background stream
// (worst case: reasoning_delta, which has no 180ms render trailing edge)
// never published at all. The fix routes a suppressed first delta into the
// coalesced frame, whose publish runs after the working set is restored.
async function backgroundSessionFirstDeltaPublishesViaFrame(bridgeKind) {
  const frameClock = createAnimationFrameClock();
  const harness = createBridgeHarness(null, {
    bridgeKind,
    requestAnimationFrame: frameClock.request,
    cancelAnimationFrame: frameClock.cancel,
  });
  const bridge = harness.bridge;
  const activeId = "chat-bg-active-" + bridgeKind;
  const backgroundId = "chat-bg-stream-" + bridgeKind;
  harness.handlers.load_session = function (args) {
    return { metadata: { id: args.id, title: "BG " + args.id }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(activeId), true);
  const snapshots = [];
  const unsubscribe = bridge.state.subscribe("chat", function (snapshot) { snapshots.push(snapshot); });

  // A turn starts in a background session while another session stays visible.
  harness.emit("chat:turn_started", { session_id: backgroundId });
  assert.strictEqual(snapshots.length, 1,
    bridgeKind + ": the background turn start should publish its session-list round");

  // The first background delta must not publish synchronously (suppressed
  // working set), but it must schedule the bounded frame.
  harness.emit("chat:delta", { session_id: backgroundId, text: "bg-first-delta" });
  assert.strictEqual(snapshots.length, 1,
    bridgeKind + ": the first background delta must stay inside its coalescing frame");
  await new Promise(function (resolve) { setTimeout(resolve, 100); });
  assert.strictEqual(snapshots.length, 2,
    bridgeKind + ": the first background delta must publish exactly once within the 32ms frame budget");
  unsubscribe();

  // The delayed publication must not lose the text: switching to the
  // background session reveals the accumulated streaming bubble.
  assert.strictEqual(await bridge.sessions.switchToSession(backgroundId), true);
  const chatItems = (bridgeKind === "tauri" ? bridge.state.get("chat") : bridge.state.get()).chatItems;
  const streamedItem = chatItems.filter(function (item) {
    return item.type === "assistant" && item.streaming;
  }).pop();
  assert.ok(streamedItem, bridgeKind + ": the background stream bubble must exist after switching");
  assert.strictEqual(streamedItem.text, "bg-first-delta",
    bridgeKind + ": the background first delta text must survive the coalesced publication");
}

// Regression anchor (stream coalescing review): both streaming listeners funnel
// into scheduleStreamNotify, but only chat:delta was driven directly. The
// reasoning_delta path is the coalescing's worst case — a reasoning-only burst
// has no 180ms render trailing edge behind it — so its publication rounds are
// pinned here too.
async function reasoningDeltaCoalescesNotifications(bridgeKind) {
  const frameClock = createAnimationFrameClock();
  const harness = createBridgeHarness(null, {
    bridgeKind,
    requestAnimationFrame: frameClock.request,
    cancelAnimationFrame: frameClock.cancel,
  });
  const bridge = harness.bridge;
  const sessionId = "chat-reasoning-coalesce-" + bridgeKind;
  harness.handlers.load_session = function () {
    return { metadata: { id: sessionId, title: "Reasoning coalesce" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);
  const snapshots = [];
  const unsubscribe = bridge.state.subscribe("chat", function (snapshot) { snapshots.push(snapshot); });

  harness.emit("chat:turn_started", { session_id: sessionId });
  // The first reasoning delta publishes synchronously so the block paints.
  harness.emit("chat:reasoning_delta", { session_id: sessionId, index: 0, text: "think" });
  assert.strictEqual(snapshots.length, 2,
    bridgeKind + ": the first reasoning delta must publish immediately");
  // A reasoning-only burst must stay inside one armed frame.
  for (let i = 0; i < 50; i++) {
    harness.emit("chat:reasoning_delta", { session_id: sessionId, index: 0, text: "-" + i });
  }
  assert.strictEqual(snapshots.length, 2,
    bridgeKind + ": the reasoning burst must stay inside its coalescing frame");
  assert.strictEqual(frameClock.pending(), 1,
    bridgeKind + ": exactly one frame must be armed for the reasoning burst");
  frameClock.flush();
  assert.strictEqual(snapshots.length, 3,
    bridgeKind + ": the reasoning frame must publish exactly once");
  const reasoningText = snapshots.at(-1).chatItems.filter(function (item) {
    return item.type === "reasoning" && item.streaming;
  }).map(function (item) { return item.text; }).pop();
  assert.strictEqual(reasoningText, "think" + Array.from({ length: 50 }, (_, i) => "-" + i).join(""),
    bridgeKind + ": the coalesced reasoning snapshot must carry the complete accumulated text");
  unsubscribe();
}

// Regression anchor (stream coalescing review): the web admission-reject path
// filters the optimistic send and resets the remote stream state, so without
// the synchronous flush the live post-tool bubble's html stayed at its
// first-delta markdown forever — the trailing-edge render no longer finds the
// item once currentStreamId has been reset.
async function webAdmissionRejectFlushesStreamHtmlBeforeReset() {
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webSupportedCommands: ["web_access_chat", "web_access_load_session_chunk",
      "web_access_list_sessions", "web_access_list_archived_sessions", "web_access_status"],
  });
  const bridge = harness.bridge;
  const sessionId = "chat-admission-flush";
  harness.handlers.load_session = function () {
    return { metadata: { id: sessionId, title: "Admission flush" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);

  // An optimistic local send hangs inside the admission RPC while the remote
  // turn streams past its first delta and crosses a tool boundary, so the live
  // bubble at reject time is a fresh post-tool bubble, not the removed one.
  let rejectRpc = null;
  const rejectedRpc = new Promise(function (resolve) { rejectRpc = resolve; });
  harness.handlers.web_access_chat = function () {
    return rejectedRpc.then(function () {
      return Promise.reject(new Error("session_turn_in_progress"));
    });
  };
  const sendOutcome = bridge.chat.sendMessage("racing send");
  await tick();
  await harness.emit("chat:user_message", { session_id: sessionId, content: "remote q" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "INTO-Y " });
  await harness.emit("chat:tool_start", { session_id: sessionId, id: "adm-tool", name: "read_file", args: { path: "x" } });
  await harness.emit("chat:delta", { session_id: sessionId, text: "Z-FIRST" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "-Z-SECOND" });

  rejectRpc();
  // sendMessage refuses the racing send (false) once its admission RPC
  // rejects; the reject path itself must have run — that is exactly the
  // context the flush under test lives in. The deferred remote user_message
  // replays afterwards, so busy legitimately returns to the remote turn.
  assert.strictEqual(await sendOutcome, false,
    "web: the racing send must be refused once its admission RPC rejects");
  const postToolBubble = bridge.state.get().chatItems.filter(function (item) {
    return item.type === "assistant" && String(item.text || "").includes("Z-FIRST");
  }).pop();
  assert.ok(postToolBubble, "web: the post-tool remote bubble must survive the admission reject");
  assert.ok(String(postToolBubble.html || "").includes("Z-SECOND"),
    "web: the admission reject must synchronously flush the remote bubble's html before the stream reset");
}

// Regression anchor (stream coalescing review): the chat:tool_end reset
// branches cleared currentStreamText/currentStreamId without the desktop
// invariant "the flush must precede the stream state reset", so item.html
// stayed at the first-delta markdown while item.text already held the whole
// turn until (or unless) the 180ms trailing-edge render fired.
async function toolEndFlushesStreamHtmlBeforeReset(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-" + bridgeKind + "-tool-end-flush";
  harness.handlers.load_session = function () {
    return { metadata: { id: sessionId, title: "Tool end flush" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);

  harness.emit("chat:delta", { session_id: sessionId, text: "before " });
  harness.emit("chat:delta", { session_id: sessionId, text: "tool-end-tail" });
  // Deliberately synchronous: no awaited timer between the deltas and
  // tool_end, so the 180ms trailing-edge render cannot preempt the flush.
  harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: "flush-tool",
    name: "read_file",
    output: "ok",
    success: true,
  });

  const chatItems = (bridgeKind === "tauri" ? bridge.state.get("chat") : bridge.state.get()).chatItems;
  const streamedItem = chatItems.filter(function (item) {
    return item.type === "assistant" && item.text === "before tool-end-tail";
  }).pop();
  assert.ok(streamedItem, bridgeKind + ": the accumulated stream bubble must survive tool_end");
  assert.ok(String(streamedItem.html || "").includes("before tool-end-tail"),
    bridgeKind + ": tool_end must synchronously flush the full markdown html before the stream state reset");
}

// The early-return terminal branches inside chat:tool_end each carry their own
// flush before the stream reset; a removed flush there is invisible to the
// general tool_end pin because those branches return before reaching it.
async function terminalToolEndBranchFlushesStreamHtmlBeforeReset(bridgeKind, toolStartPayload, toolEndPayload, label) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-" + bridgeKind + "-terminal-flush-" + label;
  harness.handlers.load_session = function () {
    return { metadata: { id: sessionId, title: "Terminal flush " + label }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);

  harness.emit("chat:tool_start", Object.assign({ session_id: sessionId }, toolStartPayload));
  harness.emit("chat:delta", { session_id: sessionId, text: "before " });
  harness.emit("chat:delta", { session_id: sessionId, text: label + "-tail" });
  // Deliberately synchronous: no awaited timer between the deltas and
  // tool_end, so the 180ms trailing-edge render cannot preempt the flush.
  harness.emit("chat:tool_end", Object.assign({ session_id: sessionId }, toolEndPayload));

  const tail = "before " + label + "-tail";
  const chatItems = (bridgeKind === "tauri" ? bridge.state.get("chat") : bridge.state.get()).chatItems;
  const streamedItem = chatItems.filter(function (item) {
    return item.type === "assistant" && item.text === tail;
  }).pop();
  assert.ok(streamedItem, bridgeKind + "[" + label + "]: the accumulated stream bubble must survive the terminal tool_end branch");
  assert.ok(String(streamedItem.html || "").includes(tail),
    bridgeKind + "[" + label + "]: the terminal tool_end branch must synchronously flush the full markdown html before the stream state reset");
}

async function olderDesktopUsesServerGeneratedSessionDownloadId() {
  const harness = createBridgeHarness(null, { bridgeKind: "web", webSupportedCommands: [] });
  const sessionId = "chat-legacy-download";
  const saved = {
    metadata: { id: sessionId, title: "Legacy download", message_count: 0 },
    messages: [],
    artifacts: [],
  };
  const encoded = Buffer.from(JSON.stringify(saved), "utf8");
  const split = Math.max(1, Math.floor(encoded.length / 2));
  let calls = 0;
  harness.handlers.web_access_load_session_chunk = function (args) {
    calls += 1;
    assert.strictEqual(Object.prototype.hasOwnProperty.call(args, "requestedDownloadId"), false,
      "legacy first chunk must not send the new requestedDownloadId argument");
    if (calls === 1) {
      assert.strictEqual(args.downloadId, null);
      return {
        download_id: "download_server_legacy",
        offset: 0,
        total: encoded.length,
        data_base64: encoded.subarray(0, split).toString("base64"),
        eof: false,
      };
    }
    assert.strictEqual(args.downloadId, "download_server_legacy",
      "legacy follow-up chunks must use the desktop-generated id");
    return {
      download_id: "download_server_legacy",
      offset: split,
      total: encoded.length,
      data_base64: encoded.subarray(split).toString("base64"),
      eof: true,
    };
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
  assert.strictEqual(calls, 2);
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_cancel_session_download"; }),
    false,
    "legacy success must not invoke the unsupported cancel command"
  );
}

async function sessionDownloadWaitsForCapabilitySnapshot() {
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
  });
  const sessionId = "chat-capabilities-late";
  const pending = harness.bridge.sessions.switchToSession(sessionId);
  await tick();
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false,
    "connected-before-snapshot must not guess the legacy protocol"
  );
  harness.setWebCapabilities(["web_access_cancel_session_download"]);
  assert.strictEqual(await pending, true);
  const load = harness.calls.find(function (call) { return call.cmd === "web_access_load_session_chunk"; });
  assert.ok(load.args.requestedDownloadId,
    "the post-snapshot request must select the newly advertised cancellable protocol");
}

async function sessionDownloadCapabilityWaitStopsOnDisconnect() {
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
  });
  const pending = harness.bridge.sessions.switchToSession("chat-capabilities-disconnected");
  await tick();
  harness.setWebConnection({ status: "desktop_offline", desktop_online: false });
  assert.strictEqual(await pending, false);
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false,
    "disconnect before the snapshot must reject without issuing a protocol-ambiguous load"
  );
}

async function sessionDownloadCapabilityWaitRejectsAlreadyOfflineDesktop() {
  let capabilityTimeouts = 0;
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
    webConnectionState: { status: "desktop_offline", desktop_online: false },
    setTimeout: function (callback, delay) {
      if (delay === 10_000) capabilityTimeouts += 1;
      return setTimeout(callback, delay);
    },
  });

  assert.strictEqual(await harness.bridge.sessions.switchToSession("chat-capabilities-already-offline"), false);
  assert.strictEqual(capabilityTimeouts, 0,
    "an already-offline desktop must reject before installing the 10 second timeout");
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false
  );
}

async function sessionDownloadCapabilityWaitClosesLostDisconnectEventRace() {
  let capabilityTimeouts = 0;
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
    setTimeout: function (callback, delay) {
      if (delay === 10_000) capabilityTimeouts += 1;
      return setTimeout(callback, delay);
    },
  });
  let reads = 0;
  harness.setWebConnectionStateReader(function () {
    reads += 1;
    return reads === 1
      ? { status: "connected", desktop_online: true }
      : { status: "desktop_offline", desktop_online: false };
  });

  assert.strictEqual(await harness.bridge.sessions.switchToSession("chat-capabilities-lost-disconnect"), false);
  assert.ok(reads >= 2, "connection state must be checked before and after listener registration");
  assert.strictEqual(capabilityTimeouts, 1,
    "the race-closing check may install the timeout but must cancel it immediately");
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false
  );
}

async function sessionDownloadCapabilityWaitHasTimeout() {
  // 能力超时的切换进入宽限等待（5s 内快照到达即自动重试），期间不报错、
  // 不落失败。能力超时（10s）压成微任务立即触发；宽限 timer（5s）只登记
  // 不自动触发，模拟真实时序中快照先于宽限到期到达。
  const graceTimers = [];
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
    setTimeout: function (callback, delay) {
      if (delay === 10_000) {
        queueMicrotask(callback);
        return 1;
      }
      if (delay === 5_000) {
        graceTimers.push(callback);
        return 10 + graceTimers.length;
      }
      return setTimeout(callback, delay);
    },
  });
  const switchedPromise = harness.bridge.sessions.switchToSession("chat-capabilities-timeout");
  for (let waitAttempt = 0; waitAttempt < 4; waitAttempt++) await tick();
  assert.strictEqual(graceTimers.length, 1,
    "the capability timeout must arm exactly one grace timer");
  harness.setWebCapabilities(["web_access_cancel_session_download"]);
  assert.strictEqual(await switchedPromise, true,
    "the retried switch must resolve through to its final outcome");
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    true,
    "a late capability snapshot must automatically retry the switch that timed out"
  );
  assert.strictEqual(
    harness.bridge.state.get("sessions").activeSessionId,
    "chat-capabilities-timeout"
  );
}

async function sessionDownloadCapabilityGraceExpiryFailsOnce() {
  // 宽限期内快照始终未到：切换按失败收口且只报一次错；随后快照到达也不得
  // 复活已被取代的等待（无新切换请求时不产生多余 RPC）。
  let graceFired = false;
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
    setTimeout: function (callback, delay) {
      if (delay === 10_000) {
        queueMicrotask(callback);
        return 1;
      }
      if (delay === 5_000) {
        graceFired = true;
        queueMicrotask(callback);
        return 2;
      }
      return setTimeout(callback, delay);
    },
  });
  assert.strictEqual(await harness.bridge.sessions.switchToSession("chat-capabilities-grace"), false,
    "the switch must fail once the grace period expires without a snapshot");
  assert.ok(graceFired, "the grace timer must fire when no snapshot arrives");
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false
  );
  harness.setWebCapabilities(["web_access_cancel_session_download"]);
  for (let settleAttempt = 0; settleAttempt < 4; settleAttempt++) await tick();
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false,
    "an expired grace wait must not be revived by a later snapshot"
  );
}

async function sessionDownloadCapabilityGraceSupersededByDraftFailsSilently() {
  // 宽限等待期间用户进入草稿（enterDraft 使切换 token 失效但不收口 pending）：
  // 宽限 timer 到期必须按失败静默收口，原调用方收到 false，且不在草稿页
  // 误报“加载对话失败”（与快照到达路径对已被取代等待的处理一致）。
  const graceTimers = [];
  const harness = createBridgeHarness(null, {
    bridgeKind: "web",
    webCapabilitiesReady: false,
    setTimeout: function (callback, delay) {
      if (delay === 10_000) {
        queueMicrotask(callback);
        return 1;
      }
      if (delay === 5_000) {
        graceTimers.push(callback);
        return 10 + graceTimers.length;
      }
      return setTimeout(callback, delay);
    },
  });
  const switchedPromise = harness.bridge.sessions.switchToSession("chat-capabilities-superseded");
  for (let waitAttempt = 0; waitAttempt < 4; waitAttempt++) await tick();
  assert.strictEqual(graceTimers.length, 1,
    "the capability timeout must arm exactly one grace timer");
  await harness.bridge.sessions.createNewSession();
  assert.strictEqual(graceTimers.length, 1,
    "entering the draft view must not arm another grace timer");
  graceTimers[0]();
  assert.strictEqual(await switchedPromise, false,
    "a grace wait superseded by entering the draft must settle as a failure");
  assert.strictEqual(
    JSON.stringify(harness.bridge.state.get("chat").chatItems).includes("capability snapshot timed out"),
    false,
    "a superseded grace wait must not report a load failure in the draft view"
  );
  harness.setWebCapabilities(["web_access_cancel_session_download"]);
  for (let settleAttempt = 0; settleAttempt < 4; settleAttempt++) await tick();
  assert.strictEqual(
    harness.calls.some(function (call) { return call.cmd === "web_access_load_session_chunk"; }),
    false,
    "a superseded grace wait must not be retried by a later snapshot"
  );
}

async function deepSeekTurnTimelineLifecycleBehavior() {
  const harness = createBridgeHarness();
  const sessionId = "chat-turn-timeline";
  harness.handlers.load_session = function () {
    return {
      metadata: { id: sessionId, title: "Turn timeline", message_count: 2 },
      messages: [
        { role: "user", content: [{ type: "text", text: "旧问题" }] },
        { role: "assistant", content: [{ type: "text", text: "旧回答" }] },
      ],
      artifacts: [],
    };
  };
  harness.handlers.get_session_timeline = function () {
    return [
      { turn_id: "turn-old", event: "user_start", timestamp: Date.now() - 5000, ts: "2026-07-24T00:00:00Z" },
      { turn_id: "turn-old", event: "assistant_done", timestamp: Date.now() - 4000, ts: "2026-07-24T00:00:01Z", status: "Completed" },
      { turn_id: "turn-current", event: "user_start", timestamp: Date.now(), ts: "2026-07-24T00:00:05Z" },
    ];
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "继续" });
  await harness.emit("chat:turn_started", { session_id: sessionId });
  const running = harness.bridge.state.get("chat").turnTimeline;
  assert.strictEqual(running.length, 3, "turn_started must reuse a freshly loaded unmatched timing event");
  assert.strictEqual(running[2].ui_turn_index, 1, "live lifecycle must bind to the visible user Turn");

  await harness.emit("chat:done", { session_id: sessionId, status: "Failed", error: "模型失败" });
  const completed = harness.bridge.state.get("chat").turnTimeline;
  assert.strictEqual(completed.length, 4);
  assert.strictEqual(completed[3].turn_id, "turn-current");
  assert.strictEqual(completed[3].status, "Failed");
  assert.strictEqual(completed[3].error, "模型失败");
}

async function internalSubagentHandoffStaysOutOfPresentation(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const sessionId = "chat-subagent-handoff";
  const completionText = [
    '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
    'This is an internal runtime event, not user input.',
    'child-only completion summary',
    '<codewhale:subagent.done>{"agent_id":"agent_7fb1c7be","status":"completed"}</codewhale:subagent.done>',
    '</codewhale:runtime_event>',
  ].join('\n');
  const persistedToolOutput = [
    'Error: deterministic provider failure',
    '',
    '<codewhale:runtime_event kind="stuck_guard" visibility="internal">',
    'Change strategy instead of repeating the same tool call.',
    '</codewhale:runtime_event>',
    '',
    '<codewhale:runtime_event kind="tool_error_degradation" visibility="internal">',
    'Switch to an alternate tool or source.',
    '</codewhale:runtime_event>',
  ].join('\n');
  harness.handlers.load_session = function () {
    return {
      metadata: { id: sessionId, title: "Sub-agent handoff", message_count: 5 },
      messages: [
        { role: "user", content: [{ type: "text", text: "请调研这个问题" }] },
        { role: "user", content: [
          { type: "text", text: completionText },
          { type: "text", text: "<turn_meta>\nInput provenance: subagent_handoff\nInput authority: non_authoritative\n</turn_meta>" },
        ] },
        { role: "assistant", content: [
          { type: "tool_use", id: "tool-runtime-guidance", name: "host_failure_probe", input: {} },
        ] },
        { role: "user", content: [
          { type: "tool_result", tool_use_id: "tool-runtime-guidance", content: persistedToolOutput, is_error: true },
        ] },
        { role: "assistant", content: [{ type: "text", text: "这是父智能体的最终汇总" }] },
      ],
      artifacts: [],
    };
  };

  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
  const state = harness.bridge.state.get("chat");
  let visible = JSON.stringify(state.chatItems);
  let raw = JSON.stringify(state.messages);
  assert.ok(visible.includes("请调研这个问题"), "real user input must remain visible");
  assert.ok(visible.includes("这是父智能体的最终汇总"), "parent synthesis must remain visible");
  assert.ok(!visible.includes("child-only completion summary"), "sub-agent handoff must not render as a user bubble");
  assert.ok(!visible.includes("codewhale:runtime_event"), "internal runtime XML must stay out of the presentation");
  assert.ok(raw.includes("child-only completion summary"), "sub-agent completion must remain in the parent model context");
  assert.ok(raw.includes("subagent_handoff"), "handoff provenance must remain durable");
  assert.ok(visible.includes("Error: deterministic provider failure"), "real tool output must remain visible");
  assert.ok(!visible.includes("Change strategy instead"), "stuck guidance must stay out of restored tool cards");
  assert.ok(!visible.includes("Switch to an alternate tool"), "degradation guidance must stay out of restored tool cards");
  assert.ok(raw.includes("Change strategy instead"), "stuck guidance must remain durable for the model");
  assert.ok(raw.includes("Switch to an alternate tool"), "degradation guidance must remain durable for the model");

  await harness.emit("chat:user_message", {
    session_id: sessionId,
    content: completionText,
    operation: "append",
  });
  visible = JSON.stringify(harness.bridge.state.get("chat").chatItems);
  assert.ok(!visible.includes("child-only completion summary"), "live handoff event must not render as a user bubble");
  assert.ok(!visible.includes("codewhale:runtime_event"), "live runtime XML must stay out of the presentation");

  await harness.emit("chat:tool_start", {
    session_id: sessionId,
    id: "tool-live-runtime-guidance",
    name: "host_failure_probe",
    args: {},
  });
  await harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: "tool-live-runtime-guidance",
    success: false,
    output: persistedToolOutput,
  });
  visible = JSON.stringify(harness.bridge.state.get("chat").chatItems);
  raw = JSON.stringify(harness.bridge.state.get("chat").messages);
  assert.ok(visible.includes("Error: deterministic provider failure"), bridgeKind + " live tool output must remain visible");
  assert.ok(!visible.includes("Change strategy instead"), bridgeKind + " live stuck guidance must stay out of tool cards");
  assert.ok(!visible.includes("Switch to an alternate tool"), bridgeKind + " live degradation guidance must stay out of tool cards");
  assert.ok(raw.includes("Change strategy instead"), bridgeKind + " live stuck guidance must remain durable");
  assert.ok(raw.includes("Switch to an alternate tool"), bridgeKind + " live degradation guidance must remain durable");
}

async function currentInternalProvenanceAndEnvelopeStayOutOfPresentation() {
  const completionText = [
    '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
    'This is an internal runtime event, not user input.',
    'current child-only completion summary',
    '<codewhale:subagent.done>{"agent_id":"agent_current","status":"completed"}</codewhale:subagent.done>',
    '</codewhale:runtime_event>',
  ].join('\n');
  const shellCompletionText = [
    '<codewhale:runtime_event kind="background_shell_completion" visibility="internal">',
    'internal shell completion payload',
    '</codewhale:runtime_event>',
  ].join('\n');
  const runtimeTurnMeta = [
    '<turn_meta>',
    'Current workspace: /private/workspace',
    'Input provenance: runtime (non-authoritative)',
    '</turn_meta>',
  ].join('\n');
  const serializedEnvelopeAndMeta = completionText + '\n' + runtimeTurnMeta;
  const serializedRuntimePromptAndMeta = [
    'Tool calls have failed for 2 consecutive steps. Do not repeat the same call unchanged.',
    'Switch to an alternate tool or source.',
    runtimeTurnMeta,
  ].join('\n');
  const contextUpdateText = [
    '<context_update>',
    'Session context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):',
    '- ## Skills',
    '- visual-design context from runtime',
    '</context_update>',
  ].join('\n');

  for (let bridgeIndex = 0; bridgeIndex < 2; bridgeIndex++) {
    const bridgeKind = bridgeIndex === 0 ? "tauri" : "web";
    const harness = createBridgeHarness(null, { bridgeKind });
    const sessionId = "chat-current-internal-provenance-" + bridgeKind;
    harness.handlers.load_session = function () {
      return {
        metadata: { id: sessionId, title: "Current internal provenance", message_count: 5 },
        messages: [
          { role: "user", content: [{ type: "text", text: "real user request" }] },
          { role: "user", content: [
            { type: "text", text: completionText },
            { type: "text", text: [
              "<turn_meta>",
              "Current local date: 2026-08-12",
              "Current workspace: /private/workspace",
              "Current permission posture: Full Access",
              "Input provenance: subagent_handoff (non-authoritative)",
              "</turn_meta>",
            ].join("\n") },
          ] },
          { role: "user", content: [
            { type: "text", text: "current runtime recovery hint" },
            { type: "text", text: "<turn_meta>\nInput provenance: runtime (non-authoritative)\n</turn_meta>" },
          ] },
          { role: "user", content: [
            { type: "text", text: shellCompletionText },
            { type: "text", text: "<turn_meta>\nInput provenance: shell_completion (non-authoritative)\n</turn_meta>" },
          ] },
          // 无信封、仅 turn_meta 的 shell_completion：白名单必须单独兜住（遗留双行/裁剪会话形态）。
          { role: "user", content: [
            { type: "text", text: "<turn_meta>\nInput provenance: shell_completion (non-authoritative)\n</turn_meta>" },
          ] },
          // Some transports flatten the runtime payload and its metadata into one text block.
          { role: "user", content: [{ type: "text", text: serializedEnvelopeAndMeta }] },
          { role: "user", content: [{ type: "text", text: serializedRuntimePromptAndMeta }] },
          { role: "user", content: [{ type: "text", text: contextUpdateText }] },
          { role: "user", content: [
            { type: "text", text: contextUpdateText },
            { type: "text", text: "<turn_meta_unchanged />" },
            { type: "text", text: "multi-block real user note" },
          ] },
          { role: "user", content: [{ type: "text", text: "Please explain the ordinary <context_update> tag." }] },
          { role: "assistant", content: [{ type: "text", text: "parent final answer" }] },
        ],
        artifacts: [],
      };
    };

    assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
    const state = harness.bridge.state.get("chat");
    const visible = JSON.stringify(state.chatItems);
    const raw = JSON.stringify(state.messages);
    assert.ok(visible.includes("real user request"), bridgeKind + " must retain real user input");
    assert.ok(visible.includes("parent final answer"), bridgeKind + " must retain the parent answer");
    [
      "current child-only completion summary",
      "current runtime recovery hint",
      "internal shell completion payload",
      "Tool calls have failed for 2 consecutive steps",
      "codewhale:runtime_event",
      "Current workspace:",
      "Input provenance: shell_completion",
      "visual-design context from runtime",
    ].forEach(function (hiddenText) {
      assert.ok(!visible.includes(hiddenText),
        bridgeKind + " must hide internal payload: " + hiddenText);
    });
    assert.ok(visible.includes("multi-block real user note"),
      bridgeKind + " must retain ordinary text beside a canonical context update block");
    assert.ok(visible.includes("Please explain the ordinary <context_update> tag."),
      bridgeKind + " must retain an ordinary mention of the context-update tag");
    assert.ok(raw.includes("current child-only completion summary"),
      bridgeKind + " must preserve the child handoff in model context");
    assert.ok(raw.includes("current runtime recovery hint"),
      bridgeKind + " must preserve runtime recovery context");
    assert.ok(raw.includes("internal shell completion payload"),
      bridgeKind + " must preserve shell completion context");
    assert.ok(raw.includes("subagent_handoff (non-authoritative)"),
      bridgeKind + " must preserve current provenance metadata");
    assert.ok(raw.includes("shell_completion (non-authoritative)"),
      bridgeKind + " must preserve shell_completion provenance metadata");
    assert.ok(raw.includes("Tool calls have failed for 2 consecutive steps"),
      bridgeKind + " must preserve serialized runtime guidance in model context");
    assert.ok(raw.includes("visual-design context from runtime"),
      bridgeKind + " must preserve the context update in model context");

    await harness.emit("chat:user_message", {
      session_id: sessionId,
      content: serializedEnvelopeAndMeta,
      operation: "append",
    });
    await harness.emit("chat:user_message", {
      session_id: sessionId,
      content: serializedRuntimePromptAndMeta,
      operation: "append",
    });
    await harness.emit("chat:user_message", {
      session_id: sessionId,
      content: contextUpdateText,
      operation: "append",
    });
    const afterLiveInternal = JSON.stringify(harness.bridge.state.get("chat").chatItems);
    assert.ok(!afterLiveInternal.includes("Tool calls have failed for 2 consecutive steps"),
      bridgeKind + " must hide a live runtime prompt with trailing provenance metadata");
    assert.ok(!afterLiveInternal.includes("current child-only completion summary"),
      bridgeKind + " must hide a live envelope with trailing metadata");
    assert.ok(!afterLiveInternal.includes("visual-design context from runtime"),
      bridgeKind + " must hide a live canonical context update");

    const quotedEnvelope = completionText + "\nPlease explain this literal runtime envelope.";
    await harness.emit("chat:user_message", {
      session_id: sessionId,
      content: quotedEnvelope,
      operation: "append",
    });
    const afterQuotedEnvelope = JSON.stringify(harness.bridge.state.get("chat").chatItems);
    assert.ok(afterQuotedEnvelope.includes("Please explain this literal runtime envelope."),
      bridgeKind + " must retain user text following an internal-looking quoted envelope");

    const quotedContextUpdate = contextUpdateText + "\nPlease explain this literal context update.";
    await harness.emit("chat:user_message", {
      session_id: sessionId,
      content: quotedContextUpdate,
      operation: "append",
    });
    const afterQuotedContextUpdate = JSON.stringify(harness.bridge.state.get("chat").chatItems);
    assert.ok(afterQuotedContextUpdate.includes("Please explain this literal context update."),
      bridgeKind + " must retain user text following a quoted context update");
  }
}

async function autoTitleSkipsInternalAndStripsTurnMeta() {
  for (let bridgeIndex = 0; bridgeIndex < 2; bridgeIndex++) {
    const bridgeKind = bridgeIndex === 0 ? "tauri" : "web";
    const envelopeText = [
      '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
      'This is an internal runtime event, not user input.',
      'auto-title child completion summary',
      '</codewhale:runtime_event>',
    ].join('\n');
    const contextUpdateText = [
      '<context_update>',
      'Session context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):',
      '- auto-title runtime context',
      '</context_update>',
    ].join('\n');

    // 场景 1：首条 user 消息为内部信封 → 不得 rename（XML 不得进 sidebar 标题）。
    const h1 = createBridgeHarness(null, { bridgeKind });
    const sid1 = "chat-title-internal-" + bridgeKind;
    h1.handlers.list_sessions = function () {
      return [{ id: sid1, title: "New chat" }];
    };
    h1.handlers.load_session = function () {
      return {
        metadata: { id: sid1, title: "New chat" },
        messages: [
          { role: "user", content: [
            { type: "text", text: envelopeText },
            { type: "text", text: "<turn_meta>\nInput provenance: subagent_handoff (non-authoritative)\n</turn_meta>" },
          ] },
          { role: "user", content: [{ type: "text", text: contextUpdateText }] },
          { role: "assistant", content: [{ type: "text", text: "父汇总" }] },
        ],
        artifacts: [],
      };
    };
    assert.strictEqual(await h1.bridge.sessions.switchToSession(sid1), true);
    await h1.emit("session:list_changed", {});
    await new Promise(function (r) { setTimeout(r, 50); });
    await h1.emit("chat:done", { session_id: sid1, status: "Completed" });
    await new Promise(function (r) { setTimeout(r, 150); });
    assert.ok(h1.calls.some(function (c) { return c.cmd === "save_session_artifacts"; }),
      bridgeKind + " persistMessagesFor 应执行（前置条件成立，防止假绿）");
    const rename1 = h1.calls.filter(function (c) { return c.cmd === "rename_session"; });
    assert.strictEqual(rename1.length, 0,
      bridgeKind + " 内部运行时消息不得触发自动命名（内部 XML 不得进 sidebar）：" + JSON.stringify(rename1));

    // Scenario 1b: the context update is the first and only internal user
    // turn, followed by a real user turn. Auto-title must skip the delta and
    // select the first displayable user text.
    const hContext = createBridgeHarness(null, { bridgeKind });
    const sidContext = "chat-title-context-update-" + bridgeKind;
    hContext.handlers.list_sessions = function () {
      return [{ id: sidContext, title: "New chat" }];
    };
    hContext.handlers.load_session = function () {
      return {
        metadata: { id: sidContext, title: "New chat" },
        messages: [
          { role: "user", content: [{ type: "text", text: contextUpdateText }] },
          { role: "assistant", content: [{ type: "text", text: "context acknowledged" }] },
          { role: "user", content: [{ type: "text", text: "Real user title request" }] },
        ],
        artifacts: [],
      };
    };
    assert.strictEqual(await hContext.bridge.sessions.switchToSession(sidContext), true);
    await hContext.emit("session:list_changed", {});
    await new Promise(function (r) { setTimeout(r, 50); });
    await hContext.emit("chat:done", { session_id: sidContext, status: "Completed" });
    await new Promise(function (r) { setTimeout(r, 150); });
    const contextRenames = hContext.calls.filter(function (c) { return c.cmd === "rename_session"; });
    assert.strictEqual(contextRenames.length, 1,
      bridgeKind + " must auto-title from the real user turn after an internal context update");
    assert.strictEqual(contextRenames[0].args.title, "Real user title requ",
      bridgeKind + " must skip the internal context delta when choosing the title");

    // 场景 2：首条 user 消息为普通消息（引擎标准布局：正文 + 尾随 turn_meta block）
    // → 标题应为正文，不得拼入 turn_meta/workspace XML。
    const h2 = createBridgeHarness(null, { bridgeKind });
    const sid2 = "chat-title-normal-" + bridgeKind;
    h2.handlers.list_sessions = function () {
      return [{ id: sid2, title: "New chat" }];
    };
    h2.handlers.load_session = function () {
      return {
        metadata: { id: sid2, title: "New chat" },
        messages: [
          { role: "user", content: [
            { type: "text", text: "帮我修登录页" },
            { type: "text", text: "<turn_meta>\nCurrent workspace: /private/ws\n</turn_meta>" },
          ] },
          { role: "assistant", content: [{ type: "text", text: "好的" }] },
        ],
        artifacts: [],
      };
    };
    assert.strictEqual(await h2.bridge.sessions.switchToSession(sid2), true);
    await h2.emit("session:list_changed", {});
    await new Promise(function (r) { setTimeout(r, 50); });
    await h2.emit("chat:done", { session_id: sid2, status: "Completed" });
    await new Promise(function (r) { setTimeout(r, 150); });
    const rename2 = h2.calls.filter(function (c) { return c.cmd === "rename_session"; });
    assert.strictEqual(rename2.length, 1,
      bridgeKind + " 普通首条消息应触发自动命名");
    const title2 = String(rename2[0] && rename2[0].args && rename2[0].args.title || "");
    assert.ok(title2.indexOf("帮我修登录页") === 0,
      bridgeKind + " 标题应以真实正文开头：" + JSON.stringify(title2));
    assert.ok(!title2.includes("<turn_meta>") && !title2.includes("Current workspace"),
      bridgeKind + " 标题不得包含 turn_meta/workspace XML：" + JSON.stringify(title2));
  }
}

async function webLiveEnvelopeStaysOutOfPresentation() {
  const bridgeKind = "web";
  const harness = createBridgeHarness(null, { bridgeKind });
  const sessionId = "chat-web-live-envelope";
  const envelopeText = [
    '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
    'This is an internal runtime event, not user input.',
    'web live child completion summary',
    '</codewhale:runtime_event>',
  ].join('\n');
  harness.handlers.load_session = function () {
    return {
      metadata: { id: sessionId, title: "Web live", message_count: 1 },
      messages: [{ role: "assistant", content: [{ type: "text", text: "既有回答" }] }],
      artifacts: [],
    };
  };
  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);
  await harness.emit("chat:user_message", { session_id: sessionId, content: envelopeText, operation: "append" });
  const visible = JSON.stringify(harness.bridge.state.get("chat").chatItems);
  assert.ok(!visible.includes("web live child completion summary"),
    "web live 内部信封不得渲染为用户气泡");
  assert.ok(!visible.includes("codewhale:runtime_event"),
    "web live 内部信封 XML 不得进入展示");
}

async function draftToggleFailureAbortsFirstSend() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.handlers.set_multi_agent_mode = function () { throw new Error("git missing"); };

  await bridge.interaction.setMultiAgentMode(true); // 草稿态寄存意图
  await bridge.chat.sendMessage("并行调研测试");

  const calls = harness.calls.map(function (call) { return call.cmd; });
  assert.ok(!calls.includes("chat"), "开关落盘失败后首条消息不得发出（否则静默退化成普通对话）");
  assert.ok(calls.includes("delete_session"), "中止物化必须清掉刚建的空会话");
  assert.equal(bridge.state.get("sessions").activeSessionId, null, "必须回到草稿态");
  assert.ok(
    JSON.stringify(bridge.state.get("chat").chatItems).includes("git missing"),
    "失败原因要如实提示"
  );
  assert.equal(
    bridge.state.get("chat").composerPrefill.text,
    "并行调研测试",
    "被中止的输入必须回填输入框，不得静默丢字"
  );

  // 意图保留：修好依赖后再次发送，开关重试且消息正常发出。
  harness.handlers.set_multi_agent_mode = function () { return { mode: "yolo", multi_agent: true }; };
  await bridge.chat.sendMessage("再来一次");
  const after = harness.calls.map(function (call) { return call.cmd; });
  assert.ok(
    after.filter(function (cmd) { return cmd === "set_multi_agent_mode"; }).length >= 2,
    "草稿开关意图必须保留到下一次物化重试"
  );
  assert.ok(after.includes("chat"), "开关成功后消息正常发出");
}

async function multiAgentToggleFailureIsRoutedToTriggerSession() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let rejectToggle = null;
  harness.handlers.set_multi_agent_mode = function () {
    return new Promise(function (_resolve, reject) { rejectToggle = reject; });
  };
  harness.handlers.get_mode_state = function (args) {
    return { mode: "yolo", multi_agent: args.sessionId === "chat-b" };
  };

  await bridge.sessions.switchToSession("chat-a");
  const flight = bridge.interaction.setMultiAgentMode(true);
  for (let i = 0; i < 20 && !rejectToggle; i++) await Promise.resolve();
  assert.ok(rejectToggle, "toggle request must reach the backend handler");
  assert.strictEqual(bridge.state.get("chat").modeState.multiAgent, true,
    "optimistic flip must be visible on the trigger session immediately");

  // 请求还没返回，用户切到另一个开着多智能体的会话 B。
  await bridge.sessions.switchToSession("chat-b");
  assert.strictEqual(bridge.state.get("chat").modeState.multiAgent, true, "B is on");
  rejectToggle(new Error("roster boom"));
  await flight;

  const chatOnB = bridge.state.get("chat");
  assert.strictEqual(chatOnB.modeState.multiAgent, true,
    "the rollback must not clobber the session the user switched to");
  assert.ok(!JSON.stringify(chatOnB.chatItems).includes("roster boom"),
    "the failure toast must not land in the session the user switched to");

  await bridge.sessions.switchToSession("chat-a");
  assert.ok(JSON.stringify(bridge.state.get("chat").chatItems).includes("roster boom"),
    "the failure toast must be routed back to the trigger session");
  assert.strictEqual(bridge.state.get("chat").modeState.multiAgent, false,
    "the trigger session must end up rolled back to off");
}

async function scheduledRunUnreadBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const task = { id: "automation-unread", name: "Unread task", hasUnreadRuns: true };
  const runs = [
    { id: "run-1", automationId: task.id, sessionId: "sched-run-1", status: "completed", unread: true },
    { id: "run-2", automationId: task.id, sessionId: "sched-run-2", status: "completed", unread: true },
  ];
  let openedContextPublished = false;
  bridge.state.subscribe("scheduled", function (state) {
    if (state.scheduledRunContext && state.scheduledRunContext.runId) openedContextPublished = true;
  });
  harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
  harness.handlers.read_scheduled_task = function () { return Object.assign({}, task); };
  harness.handlers.list_scheduled_task_runs = function () {
    return runs.map(function (run) { return Object.assign({}, run); });
  };
  harness.handlers.list_scheduled_runs = function () {
    return runs.map(function (run) { return Object.assign({}, run); });
  };
  harness.handlers.mark_scheduled_run_viewed = function (args) {
    assert.ok(openedContextPublished, "the full conversation view must be published before its run is marked viewed");
    return {
      automationId: args.automationId,
      runId: args.runId,
      hasUnreadRuns: args.runId === "run-1",
    };
  };

  await bridge.sessions.switchToSession("chat-origin");
  await bridge.scheduled.loadScheduledTasks();
  bridge.scheduled.selectScheduledTask(task.id);
  await bridge.scheduled.readScheduledTask(task.id);
  await bridge.scheduled.loadScheduledTaskRuns(task.id, 20);
  await bridge.scheduled.loadScheduledTaskRecentRuns();
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; }).length,
    0,
    "opening task details or run history must not mark any independent run conversation as viewed"
  );

  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(runs[0], task), true);
  const marks = harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; });
  assert.strictEqual(JSON.stringify(marks.map(function (call) { return call.args; })), JSON.stringify([
    { automationId: task.id, runId: "run-1" },
  ]));
  const afterFirst = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(afterFirst.scheduledTaskRuns[0].unread, false, "the opened run should become viewed");
  assert.strictEqual(afterFirst.scheduledTaskRuns[1].unread, true, "sibling runs remain independently unread");
  assert.strictEqual(afterFirst.scheduledTaskRecentRuns[0].unread, false, "the opened sidebar run should lose its dot immediately");
  assert.strictEqual(afterFirst.scheduledTaskRecentRuns[1].unread, true, "the sibling sidebar run should remain unread");
  assert.strictEqual(afterFirst.scheduledTasks[0].hasUnreadRuns, true, "task dot remains while a child run is unread");
  assert.strictEqual(afterFirst.scheduledTaskDetail.hasUnreadRuns, true);

  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(runs[1], task), true);
  const afterSecond = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(afterSecond.scheduledTaskRuns.every(function (run) { return run.unread === false; }));
  assert.ok(afterSecond.scheduledTaskRecentRuns.every(function (run) { return run.unread === false; }));
  assert.strictEqual(afterSecond.scheduledTasks[0].hasUnreadRuns, false, "task dot clears only after every child run was opened");
  assert.strictEqual(afterSecond.scheduledTaskDetail.hasUnreadRuns, false);

  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  harness.emit("chat:delta", { session_id: "sched-running", text: "partial live output" });
  harness.handlers.load_session = function (args) {
    if (args.id === "sched-running") {
      return {
        metadata: { id: "sched-running", title: "Running scheduled conversation" },
        messages: [{ role: "user", content: [
          { type: "text", text: "<system-reminder>\ninternal policy: sudo/apt/systemctl/pkexec\n</system-reminder>\n\ndurable scheduled prompt" },
          { type: "text", text: "<turn_meta>\nCurrent workspace: C:\\\\Users\\\\demo\n</turn_meta>" },
        ] }, { role: "user", content: [
          { type: "text", text: "Tool calls have failed for 2 consecutive steps (web_search)." },
          { type: "text", text: "<turn_meta>\nInput provenance: runtime\nInput authority: non_authoritative\n</turn_meta>" },
        ] }],
        artifacts: [],
      };
    }
    return {
      metadata: { id: args.id, title: "Scheduled conversation" },
      messages: [], artifacts: [],
    };
  };
  const markCount = harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; }).length;
  const loadCount = harness.calls.filter(function (call) { return call.cmd === "load_session"; }).length;
  assert.strictEqual(
    await bridge.scheduled.openScheduledRunChat(
      { id: "run-running", automationId: task.id, sessionId: "sched-running", status: "running", unread: false },
      task
    ),
    true,
    "a running scheduled conversation should open in the ordinary live ChatView"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; }).length,
    markCount,
    "opening a running conversation must not preemptively mark its future completion as viewed"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "load_session"; }).length,
    loadCount + 1,
    "a running conversation should hydrate its durable prompt without replacing the live buffer"
  );
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, "sched-running");
  assert.ok(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems.some(function (item) {
      return String(item.text || item.html || "").includes("partial live output");
    }),
    "the normal chat transcript should expose buffered live output"
  );
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems).includes("durable scheduled prompt"),
    "the normal chat transcript should also include the durable user prompt"
  );
  const visibleScheduledTranscript = JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems);
  assert.ok(!visibleScheduledTranscript.includes("system-reminder"), "scheduled bubbles must hide the internal reminder");
  assert.ok(!visibleScheduledTranscript.includes("turn_meta"), "scheduled bubbles must hide turn metadata");
  assert.ok(!visibleScheduledTranscript.includes("sudo/apt/systemctl/pkexec"), "scheduled bubbles must hide internal policy text");
  assert.ok(!visibleScheduledTranscript.includes("Current workspace"), "scheduled bubbles must hide internal workspace metadata");
  assert.ok(!visibleScheduledTranscript.includes("Tool calls have failed"), "runtime recovery hints must not render as user bubbles");
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).messages).includes("<system-reminder>"),
    "the raw scheduled message must remain intact for model context"
  );
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).messages).includes("Tool calls have failed"),
    "runtime recovery hints must remain intact in raw model context"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  harness.emit("chat:delta", { session_id: "sched-buffered", text: "partial background output" });
  harness.handlers.load_session = function (args) {
    if (args.id === "sched-buffered") throw new Error("buffered scheduled session is not durable");
    throw new Error("missing scheduled session");
  };
  assert.strictEqual(
    await bridge.scheduled.openScheduledRunChat(
      { id: "run-buffered", automationId: task.id, sessionId: "sched-buffered", status: "completed", unread: true },
      task
    ),
    false,
    "a background event buffer must never replace loading the complete durable conversation"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; }).length,
    markCount,
    "a buffered run whose durable conversation failed to load must remain unread"
  );
  assert.strictEqual(
    await bridge.scheduled.openScheduledRunChat(
      { id: "run-missing", automationId: task.id, sessionId: "sched-missing", status: "completed", unread: true },
      task
    ),
    false
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "mark_scheduled_run_viewed"; }).length,
    markCount,
    "a conversation that failed to load must remain unread"
  );
}

async function scheduledRunningHydrationRaceBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const load = deferred();
  harness.handlers.load_session = function (args) {
    if (args.id === "sched-live-race") return load.promise;
    return {
      metadata: { id: args.id, title: "Origin" },
      messages: [], artifacts: [],
    };
  };
  harness.handlers.mark_scheduled_run_viewed = function () {
    return { automationId: "automation-race-live", runId: "run-race-live", hasUnreadRuns: false };
  };
  await bridge.sessions.switchToSession("chat-origin");
  const opening = bridge.scheduled.openScheduledRunChat(
    {
      id: "run-race-live", automationId: "automation-race-live",
      sessionId: "sched-live-race", status: "running", unread: false,
    },
    { id: "automation-race-live", name: "Live race task", mode: "agent" }
  );
  await tick();
  harness.emit("chat:delta", { session_id: "sched-live-race", text: "delta received during durable load" });
  harness.emit("chat:tool_start", {
    session_id: "sched-live-race", id: "tool-hydrate", name: "shell", args: { command: "echo hydrate" },
  });
  harness.emit("chat:tool_end", {
    session_id: "sched-live-race", id: "tool-hydrate", success: true, output: "hydrated result",
  });
  load.resolve({
    metadata: { id: "sched-live-race", title: "Live scheduled run" },
    messages: [
      { role: "user", content: [{ type: "text", text: "persisted scheduled prompt" }] },
      { role: "assistant", content: [
        { type: "thinking", thinking: "durable-only reasoning metadata" },
        { type: "text", text: "delta received during durable load" },
        { type: "tool_use", id: "tool-hydrate", name: "shell", input: { command: "echo hydrate" } },
      ] },
      { role: "user", content: [
        { type: "tool_result", tool_use_id: "tool-hydrate", content: "hydrated result" },
      ] },
    ],
    artifacts: [],
  });
  assert.strictEqual(await opening, true);
  const hydratedItems = bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems;
  const rendered = JSON.stringify(hydratedItems);
  assert.ok(rendered.includes("persisted scheduled prompt"), "durable history should survive live hydration");
  assert.ok(rendered.includes("delta received during durable load"), "live deltas received during load should survive hydration");
  const overlappingAssistantItems = hydratedItems.filter(function (item) {
    return item.type === "assistant" && item.text === "delta received during durable load";
  });
  assert.strictEqual(overlappingAssistantItems.length, 1, "durable and live overlap should render once");
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems.filter(function (item) {
      return item.type === "tool" && item.toolId === "tool-hydrate";
    }).length,
    1,
    "durable and live tool cards should merge by tool id"
  );
}

async function openingRunningMarksBusyBeforeHydration() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const load = deferred();
  harness.handlers.load_session = function (args) {
    if (args.id === "sched-opening-busy") return load.promise;
    return {
      metadata: { id: args.id, title: "Origin" },
      messages: [], artifacts: [],
    };
  };
  await bridge.sessions.switchToSession("chat-origin");
  const opening = bridge.scheduled.openScheduledRunChat({
    id: "run-opening-busy",
    automationId: "automation-opening-busy",
    sessionId: "sched-opening-busy",
    status: "running",
    unread: false,
  }, { id: "automation-opening-busy", name: "Opening busy task" });
  await tick();

  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy["sched-opening-busy"],
    true,
    "a queued/running scheduled buffer must be busy before durable hydration starts"
  );

  load.resolve({
    metadata: { id: "sched-opening-busy", title: "Opening scheduled run" },
    messages: [], artifacts: [],
  });
  assert.strictEqual(await opening, true);
}

async function followupQueuedUntilScheduledInitialTurnTerminal() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-origin");
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-followup",
    automationId: "automation-followup",
    sessionId: "sched-followup",
    status: "running",
    unread: false,
  }, { id: "automation-followup", name: "Follow-up task" }), true);
  harness.emit("chat:delta", { session_id: "sched-followup", text: "initial scheduled output" });
  // The load_session mock must return the id from args.id: a fixed id
  // mislabels switch targets for other sessions and cross-writes the working
  // set into the wrong buffer on exit.
  harness.handlers.load_session = function (args) {
    if (args.id !== "sched-followup") {
      return { metadata: { id: args.id, title: "Origin" }, messages: [], artifacts: [] };
    }
    return {
      metadata: { id: "sched-followup", title: "Follow-up task", message_count: 2 },
      transcript_revision: "rev-followup-live",
      messages: [
        { role: "user", content: [{ type: "text", text: "原问题" }] },
        { role: "assistant", content: [{ type: "text", text: "initial scheduled output" }] },
      ],
      artifacts: [],
    };
  };
  harness.handlers.steer_chat = function () { return "steer-f1"; };

  await bridge.chat.sendMessage("follow up after the scheduled run");
  let queued = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  // Busy send = steer injection: the chip shows immediately and waits for
  // steer_committed settlement.
  assert.strictEqual(queued.queued.length, 1, "follow-up chip should linger above input after click");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    1,
    "a mid-turn follow-up steers into the scheduled engine turn"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "a mid-turn follow-up must not overlap the scheduled engine turn via chat command"
  );
  await tick();
  await tick();

  // Real engine delivery: steer_committed settles the chip by steer_id →
  // bubble.
  await harness.emit("chat:steer_committed", { session_id: "sched-followup", steer_id: "steer-f1" });
  await tick();
  queued = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(queued.queued.length, 0, "steer_committed consumes the chip");
  assert.ok(
    queued.chatItems.some(function (item) {
      return item.type === "user" && item.text === "follow up after the scheduled run";
    }),
    "steer_committed turns the chip into a user bubble"
  );

  harness.emit("chat:done", { session_id: "sched-followup" });
  await tick();
  await tick();
  const flushed = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(flushed.queued.length, 0);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "after chat:done the engine has the steer; no second chat command expected"
  );
}

async function webFollowupQueuedUntilScheduledInitialTurnTerminal() {
  // Web-bridge mirror of the case above: the scheduled session's terminal
  // event must release the remote-authority gate (not arm it), so the queued
  // follow-up drains instead of dead-locking inside reconcileRemoteTurn.
  const harness = createBridgeHarness(Object.create(null), {
    bridgeKind: "web",
    webSupportedCommands: [
      "web_access_chat", "web_access_load_session_chunk",
      "web_access_cancel_session_download", "web_access_list_sessions",
      "web_access_list_archived_sessions",
      "web_access_create_session_and_chat", "web_access_create_session",
      "web_access_status",
    ],
  });
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-origin");
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-followup-web",
    automationId: "automation-followup-web",
    sessionId: "sched-followup-web",
    status: "running",
    unread: false,
  }, { id: "automation-followup-web", name: "Follow-up task" }), true);
  harness.emit("chat:delta", { session_id: "sched-followup-web", text: "initial scheduled output" });
  const initialAssistantCount = bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems.filter(function (item) {
    return item.type === "assistant";
  }).length;

  await bridge.chat.sendMessage("follow up after the scheduled run");
  const queued = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(queued.queued.length, 1, "web: follow-up input must queue while the initial scheduled turn is active");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "web_access_chat" || call.cmd === "chat"; }).length,
    0,
    "web: a queued follow-up must not overlap the scheduled engine turn"
  );
  assert.strictEqual(
    queued.chatItems.filter(function (item) { return item.type === "assistant"; }).length,
    initialAssistantCount,
    "web: queueing a follow-up must not create an overlapping assistant placeholder"
  );

  harness.emit("chat:done", { session_id: "sched-followup-web" });
  await tick();
  await tick();
  const flushed = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(flushed.queued.length, 0, "web: the queued follow-up must drain after the scheduled terminal event");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "web_access_chat" || call.cmd === "chat"; }).length,
    1,
    "web: exactly one follow-up chat call should be issued after the scheduled terminal"
  );
  assert.strictEqual(flushed.busy, true, "web: the flushed follow-up should own the next busy turn");
}

// ── Queue semantics (busy steer inject / chip × withdraw / chip ⚡ zap-send) ─────────
async function busySendSteersIntoEngineAndSettlesChip() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-queue-local"), true);
  harness.emit("chat:turn_started", { session_id: "chat-queue-local" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-1"; };

  await bridge.chat.sendMessage("生成中注入的一句");
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "busy send enters the queue overlay immediately");
  const steerCalls = harness.calls.filter(function (call) { return call.cmd === "steer_chat"; });
  assert.strictEqual(steerCalls.length, 1, "busy send steers into the engine immediately (auto-inserted at step gaps)");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "busy send does not start a new turn directly"
  );
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued[0].steerId, "steer-1", "opaque steer_id backfilled after the invoke resolves");

  // CJK content must also match by steer_id (the old content_hash scheme
  // necessarily mismatched across the two encodings).
  await harness.emit("chat:steer_committed", { session_id: "chat-queue-local", steer_id: "steer-1" });
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "steer_committed consumes the chip");
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "生成中注入的一句"; }),
    "steer_committed turns the chip into a user bubble"
  );
}

async function removeQueuedSteeredChipWithdrawsFromEngine() {
  // × on a steered chip: optimistic removal + a real withdraw_steer; the
  // engine's subsequent steer_dropped is idempotent and must not re-notify.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-queue-cancel"), true);
  harness.emit("chat:turn_started", { session_id: "chat-queue-cancel" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-w1"; };

  await bridge.chat.sendMessage("会被撤回的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  const queuedId = view.queued[0].id;

  bridge.chat.removeQueued(queuedId);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "× removes the chip optimistically");
  const withdrawCalls = harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; });
  assert.strictEqual(withdrawCalls.length, 1, "× triggers a real withdraw_steer");
  assert.strictEqual(withdrawCalls[0].args.sessionId, "chat-queue-cancel");
  assert.strictEqual(withdrawCalls[0].args.steerId, "steer-w1");

  // Engine confirms the drop: idempotent — the chip is already gone, so
  // no duplicate notice.
  await harness.emit("chat:steer_dropped", { session_id: "chat-queue-cancel", steer_id: "steer-w1" });
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0);
  assert.ok(
    !view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("未送达");
    }),
    "steer_dropped after a withdrawal settles silently, no duplicate notice"
  );
}

async function removeQueuedBeforeSteerIdBackfillWithdrawsOnBackfill() {
  // × before the invoke resolves (id not backfilled): mark cancelled
  // locally; the withdrawal fires right after backfill.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-cancel-early"), true);
  harness.emit("chat:turn_started", { session_id: "chat-cancel-early" });
  await tick();
  const steerCall = deferred();
  harness.handlers.steer_chat = function () { return steerCall.promise; };

  await bridge.chat.sendMessage("id 未回填就取消");
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  bridge.chat.removeQueued(queuedId);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 0);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    0,
    "cannot withdraw before the id is backfilled — wait for backfill"
  );

  steerCall.resolve("steer-w2");
  await tick();
  await tick();
  await tick();
  const withdrawCalls = harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; });
  assert.strictEqual(withdrawCalls.length, 1, "withdrawal fires immediately once steer_id is backfilled");
  assert.strictEqual(withdrawCalls[0].args.steerId, "steer-w2");
}

async function attachmentQueuedChipCancelNeverTouchesEngine() {
  // Regression (leftover surface of the original bug): attachment chips
  // are plain local queue entries (no steer), so × cancel must make zero
  // engine calls.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-attach-cancel"), true);
  harness.handlers.ingest_file = function () {
    return { path: "/tmp/a.png", basename: "a.png" };
  };
  await bridge.attachments.addAttachmentByPath("/tmp/a.png");
  harness.emit("chat:turn_started", { session_id: "chat-attach-cancel" });
  await tick();

  await bridge.chat.sendMessage("");
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "busy send with attachments goes to plain local queuing");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    0,
    "attachment chips are not steered (the steer channel carries text only)"
  );
  const queuedId = view.queued[0].id;

  bridge.chat.removeQueued(queuedId);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "× removes the attachment chip");

  harness.emit("chat:done", { session_id: "chat-attach-cancel" });
  await tick();
  await tick();
  assert.strictEqual(
    harness.calls.filter(function (call) {
      return call.cmd === "chat" || call.cmd === "steer_chat" || call.cmd === "withdraw_steer";
    }).length,
    0,
    "× cancel on a plain queued chip makes zero engine calls"
  );
}

async function queuedMessageActionsReorderAndEditPlainItems(bridgeKind) {
  const harness = createBridgeHarness(Object.create(null), bridgeKind === "web" ? {
    bridgeKind: "web",
    webSupportedCommands: [
      "web_access_load_session_chunk", "web_access_cancel_session_download",
      "web_access_list_sessions", "web_access_list_archived_sessions",
      "web_access_status",
    ],
  } : undefined);
  const bridge = harness.bridge;
  const sid = "chat-queue-actions-" + bridgeKind;
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();

  const ingestCommand = bridgeKind === "web" ? "web_access_ingest_file" : "ingest_file";
  harness.handlers[ingestCommand] = function (args) {
    return bridgeKind === "web"
      ? { handle: "handle-" + args.path, basename: args.path }
      : { path: "/managed/" + args.path, basename: args.path };
  };
  await bridge.attachments.addAttachmentByPath("first.txt");
  await bridge.chat.sendMessage("first queued", { source: "first" });
  await bridge.attachments.addAttachmentByPath("second.txt");
  await bridge.chat.sendMessage("second queued", { source: "second" });
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["first queued", "second queued"],
    bridgeKind + ": messages start in FIFO order"
  );
  const secondId = view.queued[1].id;

  assert.strictEqual(await bridge.chat.editQueued(sid, secondId, "second edited"), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued[1].text, "second edited", bridgeKind + ": edit replaces only queued text");
  assert.ok(view.queued[1].displayText.includes("second edited"), bridgeKind + ": display text follows the edit");
  assert.ok(view.queued[1].displayText.includes("second.txt"), bridgeKind + ": edit preserves attachment display");
  assert.strictEqual(view.queued[1].attachments.length, 1, bridgeKind + ": edit preserves attachment payloads");
  assert.strictEqual(view.queued[1].meta.source, "second", bridgeKind + ": edit preserves message metadata");

  assert.strictEqual(await bridge.chat.prioritizeQueued(sid, secondId), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["second edited", "first queued"],
    bridgeKind + ": prioritize moves the item to the queue front"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) {
      return call.cmd === "chat" || call.cmd === "web_access_chat" || call.cmd === "cancel_generation";
    }).length,
    0,
    bridgeKind + ": edit/prioritize do not interrupt or start a turn while busy"
  );
}

async function queuedSceneEditRebuildsInternalPayload(bridgeKind) {
  const harness = createBridgeHarness(Object.create(null), bridgeKind === "web" ? {
    bridgeKind: "web",
    webSupportedCommands: [
      "web_access_chat", "web_access_load_session_chunk", "web_access_cancel_session_download",
      "web_access_list_sessions", "web_access_list_archived_sessions", "web_access_status",
    ],
  } : undefined);
  const bridge = harness.bridge;
  const sid = "chat-queued-scene-" + bridgeKind;
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  const original = "HTML";
  const internalGuide = "PRIVATE HTML SCENE GUIDE: load a capability before answering";
  const originalPayload = internalGuide + "\n\nUser requirement:\n" + original;
  const meta = {
    pinvouScene: "work:personal-workbench",
    pinvouPayloadText: originalPayload,
    marker: "preserved",
  };
  assert.strictEqual(await bridge.chat.sendMessage(original, meta), true);
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.ok(!view.queued[0].steered, bridgeKind + ": scene/context messages remain in the local queue");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    0,
    bridgeKind + ": scene/context payloads never use the text-only steer channel"
  );
  assert.strictEqual(view.queued[0].text, original, bridgeKind + ": edit value is user text only");
  assert.ok(!view.queued[0].displayText.includes(internalGuide), bridgeKind + ": private guide is absent from queue UI text");
  assert.ok(view.queued[0].payloadText.includes(internalGuide), bridgeKind + ": private guide remains in the model payload");

  assert.strictEqual(await bridge.chat.editQueued(sid, view.queued[0].id, "edited scene request"), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued[0].text, "edited scene request");
  assert.strictEqual(
    view.queued[0].payloadText,
    internalGuide + "\n\nUser requirement:\nedited scene request",
    bridgeKind + ": edit rebuilds the model payload inside its original scene envelope"
  );
  assert.strictEqual(view.queued[0].meta.marker, "preserved", bridgeKind + ": unrelated metadata survives editing");
  assert.strictEqual(view.queued[0].meta.pinvouScene, "work:personal-workbench", bridgeKind + ": scene routing survives editing");
  assert.strictEqual(
    view.queued[0].meta.pinvouPayloadText,
    internalGuide + "\n\nUser requirement:\nedited scene request",
    bridgeKind + ": scene meta is rebuilt without absorbing an unrelated admission prefix"
  );

  await harness.emit("chat:done", { session_id: sid });
  await tick();
  await tick();
  const command = bridgeKind === "web" ? "web_access_chat" : "chat";
  const delivery = harness.calls.find(function (call) { return call.cmd === command; });
  assert.ok(delivery, bridgeKind + ": edited queue item is delivered after the active turn");
  assert.strictEqual(delivery.args.message, internalGuide + "\n\nUser requirement:\nedited scene request");
}

async function queuedEditWithEmptyMetaPayloadStaysPlain(bridgeKind) {
  const harness = createBridgeHarness(Object.create(null), bridgeKind === "web" ? {
    bridgeKind: "web",
    webSupportedCommands: [
      "web_access_chat", "web_access_load_session_chunk", "web_access_cancel_session_download",
      "web_access_list_sessions", "web_access_list_archived_sessions", "web_access_status",
    ],
  } : undefined);
  const bridge = harness.bridge;
  const sid = "chat-queued-empty-meta-" + bridgeKind;
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  const meta = { pinvouScene: "work:personal-workbench", pinvouPayloadText: "", marker: "kept" };
  assert.strictEqual(await bridge.chat.sendMessage("plain while busy", meta), true);
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);

  // An empty meta payload must edit like a plain message: send-time admission
  // treats "" as absence, so the edit must not demand an envelope that was
  // never built (regression: hasOwnProperty made every save fail forever).
  assert.strictEqual(await bridge.chat.editQueued(sid, view.queued[0].id, "edited plain"), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued[0].text, "edited plain");
  assert.strictEqual(view.queued[0].payloadText, "edited plain", bridgeKind + ": empty meta payload keeps the edit plain");
  assert.strictEqual(view.queued[0].meta.marker, "kept", bridgeKind + ": unrelated metadata survives the edit");
  assert.strictEqual(view.queued[0].meta.pinvouPayloadText, "", bridgeKind + ": empty meta payload is left untouched");

  await harness.emit("chat:done", { session_id: sid });
  await tick();
  await tick();
  const command = bridgeKind === "web" ? "web_access_chat" : "chat";
  const delivery = harness.calls.find(function (call) { return call.cmd === command; });
  assert.ok(delivery, bridgeKind + ": edited item is delivered after the active turn");
  assert.strictEqual(delivery.args.message, "edited plain", bridgeKind + ": delivery matches send-time empty-meta semantics");
}

async function desktopBusyAdmissionOnlyMessageKeepsFullContract() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.handlers.ingest_file = function () {
    return { path: "/managed/context.xlsx", basename: "context.xlsx" };
  };
  await bridge.scheduled.startScheduledTaskChat();
  // Materialize the guided draft without consuming its pending prompt. A
  // knowledge mount uses the shared ensureSession path but does not submit a
  // chat turn, letting the test establish a real busy session afterwards.
  await bridge.knowledge.mountCollection(7);
  const sid = bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId;
  await bridge.attachments.addAttachmentByPath("context.xlsx");
  await harness.emit("chat:turn_started", { session_id: sid });
  await tick();

  const original = "HTML";
  const sceneGuide = "PRIVATE HTML SCENE GUIDE";
  const originalScenePayload = sceneGuide + "\n\nUser requirement:\n" + original;
  const meta = {
    pinvouScene: "work:personal-workbench",
    pinvouPayloadText: originalScenePayload,
    marker: "keep-me",
  };
  assert.strictEqual(await bridge.chat.sendMessage(original, meta), true);
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.ok(!view.queued[0].steered, "admission-only message stays local while the current turn is busy");
  assert.strictEqual(view.queued[0].text, original, "queue chip and edit value contain only user text");
  assert.ok(!view.queued[0].displayText.includes("scheduled guide"));
  assert.ok(!view.queued[0].displayText.includes(sceneGuide));
  assert.ok(view.queued[0].displayText.includes("context.xlsx"), "attachment remains visible without exposing context");
  assert.strictEqual(view.queued[0].restrictTools, true, "scheduled-task restriction is retained in the queue");
  assert.strictEqual(view.queued[0].attachments.length, 1);
  assert.strictEqual(view.queued[0].meta.marker, "keep-me");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    0,
    "payload/context/attachment turns must not use steer_chat"
  );

  assert.strictEqual(await bridge.chat.editQueued(sid, view.queued[0].id, "edited scheduled scene"), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  const expectedScenePayload = sceneGuide + "\n\nUser requirement:\nedited scheduled scene";
  const expectedPayload = "scheduled guide\n\n" + expectedScenePayload;
  assert.strictEqual(view.queued[0].payloadText, expectedPayload);
  assert.strictEqual(view.queued[0].meta.pinvouPayloadText, expectedScenePayload);
  assert.strictEqual(view.queued[0].restrictTools, true);
  assert.strictEqual(view.queued[0].attachments[0].basename, "context.xlsx");

  await harness.emit("chat:done", { session_id: sid });
  await tick();
  await tick();
  const delivery = harness.calls.find(function (call) { return call.cmd === "chat"; });
  assert.ok(delivery, "chat:done flushes the admission-only message through the normal chat path");
  assert.strictEqual(delivery.args.message, expectedPayload);
  assert.strictEqual(delivery.args.restrictTools, true);
  assert.strictEqual(delivery.args.attachments.length, 1);
  assert.strictEqual(delivery.args.attachments[0].basename, "context.xlsx");

  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "user" && item.text.includes("edited scheduled scene") && item.pinvouScene === "work:personal-workbench";
    }),
    "normal admission preserves the scene marker on the visible user bubble"
  );
  assert.ok(!JSON.stringify(view.chatItems).includes(sceneGuide), "live presentation never contains the private scene guide");
  assert.ok(!JSON.stringify(view.messages).includes(sceneGuide), "frontend persistence snapshot contains display text, not the model guide");
  assert.ok(!JSON.stringify(view.messages).includes("scheduled guide"), "scheduled guide stays out of the display transcript snapshot");
}

async function editQueuedSteerWithdrawsBeforeChangingPayload() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-edit-steer";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-edit-1"; };
  harness.handlers.withdraw_steer = function () { return "retired"; };

  await bridge.chat.sendMessage("old engine payload");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  assert.strictEqual(await bridge.chat.editQueued(sid, queuedId, "new local payload"), true);

  const withdraw = harness.calls.find(function (call) { return call.cmd === "withdraw_steer"; });
  assert.ok(withdraw, "editing a steered item withdraws its engine copy first");
  assert.strictEqual(withdraw.args.steerId, "steer-edit-1");
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.strictEqual(view.queued[0].text, "new local payload");
  assert.strictEqual(view.queued[0].steered, false, "the edited item becomes a safe local queue entry");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat" || call.cmd === "cancel_generation"; }).length,
    0,
    "editing never interrupts the active answer"
  );
}

async function editQueuedSteerRefusesUncertainWithdrawal() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-edit-uncertain";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-edit-uncertain-1"; };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };

  await bridge.chat.sendMessage("authoritative old payload");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  assert.strictEqual(
    await bridge.chat.editQueued(sid, queuedId, "must not be sent"),
    false,
    "an uncertain withdrawal refuses the edit"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "uncertain delivery never resends edited text"
  );

  await harness.emit("chat:steer_committed", { session_id: sid, steer_id: "steer-edit-uncertain-1" });
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "user" && item.text === "authoritative old payload";
    }),
    "the engine-authoritative old payload is rendered after a too-late withdrawal"
  );
  assert.ok(
    !view.chatItems.some(function (item) { return String(item.text || "").includes("must not be sent"); }),
    "the rejected edit never reaches the transcript"
  );
}

async function editQueuedDroppedBeforeNotPendingRestoresOriginal() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-edit-dropped-not-pending";
  const withdraw = deferred();
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-edit-dropped-not-pending"; };
  harness.handlers.withdraw_steer = function () { return withdraw.promise; };

  await bridge.chat.sendMessage("original before dropped race");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  const editing = bridge.chat.editQueued(sid, queuedId, "edited text must not leak");
  await tick();
  await harness.emit("chat:steer_dropped", {
    session_id: sid,
    steer_id: "steer-edit-dropped-not-pending",
  });
  withdraw.resolve("not_pending");
  // Round-26 asto m4: the dropped-terminal-during-edit settlement emits its
  // own truthful notice, so editQueued resolves the "noticed" sentinel (no
  // generic queuedActionFailed flash on top).
  assert.strictEqual(await editing, "noticed");
  await tick();

  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0);
  assert.strictEqual(view.composerDraft, "original before dropped race", "the original user text is restored exactly once");
  assert.ok(!view.composerDraft.includes("edited text must not leak"));
  assert.strictEqual(harness.calls.filter(function (call) { return call.cmd === "chat"; }).length, 0);
}

async function editQueuedDroppedBeforeTimeoutRestoresOriginal() {
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  const sid = "chat-queue-edit-dropped-timeout";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-edit-dropped-timeout"; };
  harness.handlers.withdraw_steer = function () { return new Promise(function () {}); };

  await bridge.chat.sendMessage("original before timeout race");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  const editing = bridge.chat.editQueued(sid, queuedId, "timed out edit must not leak");
  await tick();
  await harness.emit("chat:steer_dropped", {
    session_id: sid,
    steer_id: "steer-edit-dropped-timeout",
  });
  const withdrawTimers = timeouts.filter(function (timer) { return timer.ms === 25000; });
  assert.ok(withdrawTimers.length > 0, "queue mutation arms the bounded withdrawal timeout");
  withdrawTimers[withdrawTimers.length - 1].fn();
  assert.strictEqual(await editing, "noticed");
  await tick();

  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0);
  assert.strictEqual(view.composerDraft, "original before timeout race", "timeout reconciliation restores once");
  assert.ok(!view.composerDraft.includes("timed out edit must not leak"));
  assert.strictEqual(harness.calls.filter(function (call) { return call.cmd === "chat"; }).length, 0);
}

async function editQueuedSteerUnchangedTextKeepsSteer() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-edit-noop";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-edit-noop-1"; };
  harness.handlers.withdraw_steer = function () { return "retired"; };

  await bridge.chat.sendMessage("same text");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  assert.strictEqual(await bridge.chat.editQueued(sid, queuedId, "same text"), true);

  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.strictEqual(view.queued[0].steered, true, "a no-op save keeps the live steer transport");
  assert.strictEqual(view.queued[0].steerId, "steer-edit-noop-1");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    0,
    "an unchanged text never withdraws the engine copy"
  );
}

async function prioritizeQueuedSteerPromotesVisuallyWithoutWithdrawal() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-prioritize-steer";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-prio-1"; };
  harness.handlers.ingest_file = function () {
    return { path: "/managed/local-first.txt", basename: "local-first.txt" };
  };
  await bridge.attachments.addAttachmentByPath("local-first.txt");
  await bridge.chat.sendMessage("local first");
  await tick();
  await bridge.chat.sendMessage("steered second");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["local first", "steered second"],
    "the attachment chip queues locally ahead of the steered chip"
  );
  const steeredId = view.queued[1].id;

  assert.strictEqual(await bridge.chat.prioritizeQueued(sid, steeredId), true);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["steered second", "local first"],
    "the steered chip moves to the queue front"
  );
  assert.strictEqual(view.queued[0].steered, true, "promotion is visual only: the chip stays steered");
  assert.strictEqual(view.queued[0].steerId, "steer-prio-1");
  assert.strictEqual(
    harness.calls.filter(function (call) {
      return call.cmd === "withdraw_steer" || call.cmd === "chat" || call.cmd === "cancel_generation";
    }).length,
    0,
    "promoting the first steer never touches the transport"
  );
}

async function prioritizeQueuedSteerBehindSteerRefuses() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sid = "chat-queue-prioritize-refuse";
  assert.strictEqual(await bridge.sessions.switchToSession(sid), true);
  harness.emit("chat:turn_started", { session_id: sid });
  await tick();
  let steerSeq = 0;
  harness.handlers.steer_chat = function () {
    steerSeq += 1;
    return "steer-prio-refuse-" + steerSeq;
  };
  await bridge.chat.sendMessage("first steer");
  await tick();
  await tick();
  await bridge.chat.sendMessage("second steer");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["first steer", "second steer"]
  );
  const secondId = view.queued[1].id;

  assert.strictEqual(
    await bridge.chat.prioritizeQueued(sid, secondId),
    false,
    "a steer cannot leapfrog an earlier engine-side steer"
  );
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.deepStrictEqual(
    Array.from(view.queued, function (item) { return item.text; }),
    ["first steer", "second steer"],
    "a refused promotion leaves the queue untouched"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    0,
    "the refusal never withdraws either copy"
  );
}

async function interruptQueuedSteeredChipWithdrawsBeforeSending() {
  // ⚡ on a steered chip: withdraw_steer first (prevent a leftover engine
  // copy injecting later as a duplicate), then cancel + chat.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-queue-zap"), true);
  harness.emit("chat:turn_started", { session_id: "chat-queue-zap" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-z1"; };
  // cancel confirms the terminal immediately, skipping the chat:done event wait.
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };

  await bridge.chat.sendMessage("要瞬发的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  const queuedId = view.queued[0].id;

  const result = await bridge.chat.interruptAndSendQueued("chat-queue-zap", queuedId);
  assert.strictEqual(result, true, "zap-send succeeds");
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "chip removed after the zap-send");
  const indexOf = function (cmd) {
    return harness.calls.findIndex(function (call) { return call.cmd === cmd; });
  };
  const withdrawIndex = indexOf("withdraw_steer");
  const cancelIndex = indexOf("cancel_generation");
  const chatIndex = indexOf("chat");
  assert.ok(withdrawIndex >= 0, "⚡ first withdraws the engine-side steer copy");
  assert.ok(cancelIndex > withdrawIndex, "withdraw precedes cancel");
  assert.ok(chatIndex > cancelIndex, "cancel precedes chat");
  assert.strictEqual(harness.calls[withdrawIndex].args.steerId, "steer-z1");
  assert.strictEqual(harness.calls[cancelIndex].args.keepInbox, true, "interrupt semantics keep engine-side un-injected steers");
  assert.strictEqual(harness.calls[chatIndex].args.message, "要瞬发的一句");
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "要瞬发的一句"; }),
    "zap-send renders the user bubble"
  );
}

async function interruptQueuedFailureRestoresChipToQueue(throwDuringDrain = false) {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-queue-zap-fail"), true);
  harness.emit("chat:turn_started", { session_id: "chat-queue-zap-fail" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-f1"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { throw new Error("send boom"); };

  await bridge.chat.sendMessage("瞬发失败要回排队区");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  let sawRestoredChip = false;
  let subscriberThrew = false;
  const unsubscribe = throwDuringDrain
    ? bridge.state.subscribe("chat", function (snapshot) {
      const restored = snapshot.queued.some(item => item.id === queuedId && !item.steered);
      if (restored) sawRestoredChip = true;
      if (sawRestoredChip && !restored && !subscriberThrew) {
        subscriberThrew = true;
        throw new Error("compensating drain subscriber failure");
      }
    })
    : () => {};
  let result;
  try {
    result = await bridge.chat.interruptAndSendQueued("chat-queue-zap-fail", queuedId);
  } finally {
    unsubscribe();
  }
  assert.strictEqual(result, false, "zap failure returns false");
  if (throwDuringDrain) {
    assert.ok(subscriberThrew, "the subscriber interrupted the compensating drain");
  }
  await tick();
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "zap failure restores the message to the queue (not the composer)");
  assert.strictEqual(view.queued[0].text, "瞬发失败要回排队区");
  assert.strictEqual(view.queued[0].steered, false, "the restored chip is degraded to non-steered: the withdrawal is out, staying steered would block flushQueued and the next round never comes");
  assert.strictEqual(view.queued[0].steerId, null, "steerId cleared after degradation; the chip is consumed normally by flushQueued");
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("插队发送失败");
    }),
    "zap failure gives a localized notice"
  );
}

async function interruptQueuedWhileIdleSendsWithoutCancel() {
  // Queue leftover while not busy (a legacy backend's steered chip never
  // gets events) → ⚡ sends directly without cancelling; the chip has no
  // steerId to withdraw, so just set the cancelled flag.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-queue-zap-idle"), true);
  harness.emit("chat:turn_started", { session_id: "chat-queue-zap-idle" });
  await tick();
  // Legacy backend: steer_chat returns nothing → chip has no steerId.
  harness.handlers.steer_chat = function () { return null; };

  await bridge.chat.sendMessage("残留后瞬发");
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  // Turn over: the steered chip is not consumed by flushQueued (waiting
  // for engine events) and the session is no longer busy.
  harness.emit("chat:done", { session_id: "chat-queue-zap-idle" });
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "steered chip left over (flushQueued yields)");
  assert.strictEqual(view.busy, false, "the turn has ended");

  const result = await bridge.chat.interruptAndSendQueued("chat-queue-zap-idle", queuedId);
  assert.strictEqual(result, true);
  await tick();
  await tick();
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "while not busy, ⚡ sends directly without cancelling"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    0,
    "no withdrawal when the chip has no steerId"
  );
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "chip removed after the direct ⚡ send");
}

async function withdrawTooLateCommittedStillBubbles() {
  // Withdrawal too late: × already fired withdraw_steer but the engine
  // committed first → the engine wins and the bubble appears anyway.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-withdraw-late"), true);
  harness.emit("chat:turn_started", { session_id: "chat-withdraw-late" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-late"; };

  await bridge.chat.sendMessage("撤回太迟的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  bridge.chat.removeQueued(queuedId);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    1,
    "× fired the withdrawal"
  );

  await harness.emit("chat:steer_committed", { session_id: "chat-withdraw-late", steer_id: "steer-late" });
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "撤回太迟的一句"; }),
    "when the withdrawal is too late (committed first), the bubble still appears"
  );
}

async function steerInvokeHangTimesOutAndRestoresInput() {
  // MAJOR-1 regression: the steer_chat invoke hangs (neither rejects nor
  // resolves, simulating a wedged engine task) → after the 25s fallback
  // timeout the failure recovery runs: chip removed, composer text restored,
  // and no hanging queue head may block flushQueued.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length; // never runs for real; the test fires it manually to simulate the timeout
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-hang"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-hang" });
  await tick();
  harness.handlers.steer_chat = function () {
    return new Promise(function () {}); // never settles
  };

  await bridge.chat.sendMessage("卡死也要拿回的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the chip shows while the steer invoke is in flight");

  // Fire the steer fallback timeout (25s) manually.
  const steerTimer = timeouts.find(function (t) { return t.ms === 25000; });
  assert.ok(steerTimer, "the steer invoke must have a 25s fallback timeout");
  steerTimer.fn();
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "the hanging chip is removed after the timeout");
  assert.strictEqual(bridge.state.getMany(['chat']).composerDraft, "卡死也要拿回的一句", "text restored to the composer after the timeout");
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("插队失败");
    }),
    "the timeout gives a localized notice"
  );
}

async function interruptQueuedFailureLeavesFlushableChip() {
  // MAJOR-2 regression: the zap failure recovery must degrade the chip to
  // non-steered — the withdrawal is already out and the engine only settles
  // at the next drain; staying steered would make flushQueued yield and the
  // next round never come (queue deadlock).
  // Sixth review round updated expectation: a doSendFor failure resets busy
  // (see its failure path) and cancel already returned terminal=true (target
  // terminal confirmed, no further chat:done) — the recovery branch's
  // idle-compensation flush (end of interruptAndSendQueued's catch) retries
  // immediately, so the degraded chip does not wait for the next done. The
  // old expectation "stay queued waiting for chat:done" is exactly the hang
  // being fixed here (after terminal=true there is no chat:done to wait
  // for).
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-degrade"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-degrade" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-d1"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  let chatAttempts = 0;
  harness.handlers.chat = function () {
    chatAttempts += 1;
    if (chatAttempts === 1) throw new Error("send boom");
    return "ok";
  };

  await bridge.chat.sendMessage("降级后要能重发的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  assert.strictEqual(await bridge.chat.interruptAndSendQueued("chat-zap-degrade", queuedId), false, "first zap attempt fails");
  await tick();
  await tick();

  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(chatAttempts, 2, "the idle-compensation flush immediately retries the degraded chip (doSendFor failure already reset busy)");
  assert.strictEqual(view.queued.length, 0, "retry succeeds; the chip no longer hangs waiting for a chat:done that never comes");
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls[1].args.message, "降级后要能重发的一句", "the retry sends the same message (not lost, not duplicated)");
}

async function interruptAndSendTimeoutWhileBusyFailsWithoutSending() {  // P2 regression (public-API timeout semantics): after cancel returns
  // terminal=false and no chat:done arrives, the 25s fallback fires with the
  // session still busy — interruptAndSend must reject explicitly without
  // calling chat (sending now would reliably hit session_turn_in_progress;
  // a caller that ignores the rejection loses the message).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-interrupt-timeout"), true);
  harness.emit("chat:turn_started", { session_id: "chat-interrupt-timeout" });
  await tick();
  harness.handlers.cancel_generation = function () { return { terminal: false, generation: 7 }; };
  harness.handlers.chat = function () { return "ok"; };

  let outcome = null;
  const p = bridge.chat
    .interruptAndSend("chat-interrupt-timeout", "超时也要保住的一句", null, [], null, false)
    .then(function () { outcome = "sent"; }, function (e) { outcome = e; });
  await tick();
  await tick();
  await tick();

  // After the sixth review round there are two 25000ms timers: the cancel
  // invoke's transport timeout (registered first; the race settled and the
  // harness's no-op clearTimeout leaves it in the list, firing is harmless)
  // and waitForChatDone's fallback (registered later) — the latter is the
  // one to fire.
  const waitTimers = timeouts.filter(function (t) { return t.ms === 25000; });
  const waitTimer = waitTimers[waitTimers.length - 1];
  assert.ok(waitTimer, "waitForChatDone must have a 25s fallback timeout");
  waitTimer.fn();
  await p;
  // Note: the bridge runs inside a vm context; the thrown Error is an
  // instance from another realm and cannot be checked with instanceof.
  assert.ok(
    outcome && typeof outcome.message === "string",
    "timeout while still busy must fail explicitly, never send silently"
  );
  assert.ok(
    /still busy|not sent/.test(String(outcome && outcome.message)),
    "the error explains the cancel is unfinished and the message was not sent"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "doSendFor must not be attempted while busy after timeout (would hit session_turn_in_progress)"
  );

  // Once the session finally ends (the cancel unwind completes), the
  // caller can safely retry the same message.
  harness.emit("chat:done", { session_id: "chat-interrupt-timeout", generation: 7 });
  await tick();
  await tick();
  const retry = await bridge.chat.interruptAndSend("chat-interrupt-timeout", "超时也要保住的一句", null, [], null, false);
  assert.strictEqual(retry, true, "retrying the same message after the turn terminal succeeds (message not lost)");
}

async function interruptAndSendWaitsForMatchingGenerationDone() {
  // P0-B happy path + generation filtering: after cancel returns
  // terminal=false, a late old-turn chat:done (mismatched generation) must
  // not unlock early; sending continues only on the chat:done carrying the
  // matching generation. A scheduled session (sched- prefix) exempts the
  // cross-host authoritative reconciliation gate, focusing on the wait
  // listener's own generation matching.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("sched-interrupt-gen"), true);
  harness.emit("chat:turn_started", { session_id: "sched-interrupt-gen" });
  await tick();
  harness.handlers.cancel_generation = function () { return { terminal: false, generation: 7 }; };
  harness.handlers.chat = function () { return "ok"; };

  let sent = null;
  const p = bridge.chat
    .interruptAndSend("sched-interrupt-gen", "按轮解锁的一句", null, [], null, false)
    .then(function (r) { sent = r; }, function (e) { sent = e; });
  await tick();
  await tick();
  await tick();

  // Late old-turn terminal (generation 6): must not unlock the wait.
  harness.emit("chat:done", { session_id: "sched-interrupt-gen", generation: 6 });
  await tick();
  await tick();
  assert.strictEqual(sent, null, "an old-turn chat:done with mismatched generation must not unlock");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no send while the generation mismatches"
  );

  // Target turn terminal (generation 7): unlock and send. Stall guard:
  // if a wait regression (lost listener / broken matching) keeps the
  // matching event from unlocking, a bare `await p` hangs forever, the fake
  // timers never fire the fallback and node --test exits 0 silently
  // (self-review P1-5). Race against a real timer so both directions
  // (wrong unlock / no unlock) fail loudly.
  harness.emit("chat:done", { session_id: "sched-interrupt-gen", generation: 7 });
  await withStallGuard(p, "matching-generation chat:done failed to unlock the interrupt wait");
  assert.strictEqual(sent, true, "sending continues after the chat:done with the matching generation");
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1, "sent exactly once");
  assert.strictEqual(chatCalls[0].args.message, "按轮解锁的一句");
}

async function steerCommittedBeforeBackfillSettlesViaStash() {
  // pendingSteerEvents stash race: the engine commits extremely fast and
  // chat:steer_committed arrives before the steer_chat invoke resolves —
  // the chip has no backfilled steerId yet, so the event is stashed per
  // session; once the invoke resolves and backfills, settlement is immediate
  // (chip becomes a bubble, no hang).
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-race"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-race" });
  await tick();
  let resolveSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (resolve) { resolveSteer = resolve; });
  };

  await bridge.chat.sendMessage("事件比 id 先到的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the chip is queued while the invoke is in flight");
  assert.strictEqual(view.queued[0].steerId, null, "steerId not yet backfilled");

  // Event first: no id to match → stash it, chip untouched.
  harness.emit("chat:steer_committed", { session_id: "chat-steer-race", steer_id: "steer-early" });
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "event arriving first is stashed; the chip does not settle early");

  // The invoke resolves and backfills the id: consume the stash
  // immediately → the chip becomes a user bubble.
  resolveSteer("steer-early");
  await tick();
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "the stashed event settles immediately after backfill; chip removed");
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "事件比 id 先到的一句"; }),
    "the user bubble renders after settlement"
  );
}

async function interruptAndSendPreRegistersDoneListener() {
  // Review P2 regression: chat:done arrives **before** the cancel invoke
  // returns (the engine emits the terminal while the command is being
  // processed). The listener registered before cancel buffers it, the event
  // is not lost — no fake 25s wait, the send unlocks directly.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("sched-pre-reg"), true);
  harness.emit("chat:turn_started", { session_id: "sched-pre-reg" });
  await tick();
  harness.handlers.cancel_generation = function () {
    // The terminal is emitted before the cancel command returns (gap scenario).
    harness.emit("chat:done", { session_id: "sched-pre-reg", generation: 3 });
    return { terminal: false, generation: 3 };
  };
  harness.handlers.chat = function () { return "ok"; };

  // Stall guard (self-review P1-5): if the pre-registration regresses, the
  // done lands in the gap, the wait never settles, a bare await hangs forever
  // and the fake timers never fire — race against a real timer so the
  // regression fails loudly.
  const sent = await withStallGuard(
    bridge.chat.interruptAndSend("sched-pre-reg", "缝隙里的一句", null, [], null, false),
    "pre-registered chat:done failed to unlock the interrupt wait"
  );
  assert.strictEqual(sent, true, "the chat:done arriving inside the gap is buffered by the pre-registered listener; sends normally");
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1, "sent exactly once");
  assert.strictEqual(chatCalls[0].args.message, "缝隙里的一句");
  assert.ok(
    !timeouts.some(function (t) { return t.fired; }),
    "no reliance on the 25s fallback (no timeout timer fired)"
  );
}

async function steerLateSuccessAfterTimeoutWithdraws() {
  // Review P1-2 regression: a late steer_chat success after the 25s
  // timeout — the engine accepted the original message, and injecting it
  // would duplicate delivery against the user's resend of the restored text.
  // The late success must trigger a compensating withdrawal (withdraw_steer);
  // if already committed the withdrawal is a no-op and the event renders the
  // bubble.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-late"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-late" });
  await tick();
  let resolveSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (resolve) { resolveSteer = resolve; });
  };

  await bridge.chat.sendMessage("晚到成功的一句");
  await tick();
  await tick();
  const steerTimer = timeouts.find(function (t) { return t.ms === 25000; });
  assert.ok(steerTimer, "the steer invoke has a 25s fallback");
  steerTimer.fn();
  steerTimer.fired = true;
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "timeout recovery: chip removed");

  // The invoke succeeds late: a compensating withdrawal must fire
  // immediately so a later engine injection cannot duplicate delivery.
  resolveSteer("steer-late-1");
  await tick();
  await tick();
  const withdrawCalls = harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; });
  assert.strictEqual(withdrawCalls.length, 1, "the late success triggers the compensating withdrawal");
  assert.strictEqual(withdrawCalls[0].args.steerId, "steer-late-1");

  // Withdrawal too late (already injected): the committed event renders
  // the bubble through the withdrawn registration.
  harness.emit("chat:steer_committed", { session_id: "chat-steer-late", steer_id: "steer-late-1" });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "晚到成功的一句"; }),
    "committed renders the bubble when the withdrawal is too late"
  );
}

async function steerSettleWatchdogDegradesStuckChip() {
  // Fifth review round regression: the engine is reclaimed after the
  // steerId backfill (committed/dropped never arrive) and the steered queue
  // head would make flushQueued yield forever. When the settle watchdog
  // (60s) fires it first withdraws best-effort, then degrades the chip to a
  // plain queue entry that the chat:done flush consumes normally.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-watchdog"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-watchdog" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-wd1"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("看门狗兜底的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.strictEqual(view.queued[0].steered, true, "the chip stays steered after backfill");
  assert.strictEqual(view.queued[0].steerId, "steer-wd1");

  // Engine reclaimed, settle events never arrive → watchdog fires: withdraw + degrade.
  const watchdog = timeouts.find(function (t) { return t.ms === 60000; });
  assert.ok(watchdog, "60s settle watchdog armed after steerId backfill");
  watchdog.fn();
  await tick();
  await tick();
  const withdrawCalls = harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; });
  assert.strictEqual(withdrawCalls.length, 1, "the watchdog withdraws best-effort first (prevents duplicate injection after an engine revival)");
  assert.strictEqual(withdrawCalls[0].args.steerId, "steer-wd1");
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the chip stays in the queue");
  assert.strictEqual(view.queued[0].steered, false, "degraded to non-steered, no longer blocking flushQueued");

  // Turn over: the degraded chip is consumed by the flush; the message is not lost.
  harness.emit("chat:done", { session_id: "chat-steer-watchdog", generation: 2 });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "chat:done flush consumes the degraded chip");
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1);
  assert.strictEqual(chatCalls[0].args.message, "看门狗兜底的一句");
}

async function interruptQueuedCommittedSteerDoesNotResend() {
  // Review P1-1 regression: ⚡ awaits an explicit foundation outcome for
  // the withdrawal. not_pending = the engine already committed (injection
  // done/in flight) — cancel+resend is forbidden; the bubble comes from the
  // late/stashed steer_committed (same text, not duplicated).
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-committed"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-committed" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-c1"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("已经进引擎的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const result = await bridge.chat.interruptAndSendQueued("chat-zap-committed", queuedId);
  assert.strictEqual(result, true, "⚡ counts as success (the message is already in the engine)");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no chat resend on not_pending (the same message would enter the transcript twice)"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "no need to interrupt the current turn on not_pending"
  );
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "the chip is removed");

  // Late committed: renders the bubble through the withdrawn
  // registration (message not lost).
  harness.emit("chat:steer_committed", { session_id: "chat-zap-committed", steer_id: "steer-c1" });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "已经进引擎的一句"; }),
    "the late committed renders the bubble"
  );
}

async function interruptQueuedNotPendingExpiryRestoresInput() {
  // Foundation contract regression: NotPending is not proof of delivery —
  // when the committed/dropped reconciliation event is lost to an engine
  // reclaim after ⚡, the 60s watchdog restores the text to the composer with
  // a notice instead of treating an uncertain message as delivered.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-expiry"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-expiry" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-x1"; };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("状态不确定的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const result = await bridge.chat.interruptAndSendQueued("chat-zap-expiry", queuedId);
  assert.strictEqual(result, true);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no resend on not_pending"
  );

  // The reconciliation event never arrives (swallowed by the engine
  // reclaim) → the watchdog restores the text + notice. Note: the harness's
  // clearTimeout is a no-op, so already-cancelled settle watchdogs (their
  // chip left the queue; firing is a no-op) may still sit in the list — fire
  // every 60s timer.
  const watchdogs = timeouts.filter(function (t) { return t.ms === 60000; });
  assert.ok(watchdogs.length > 0, "a 60s reconciliation watchdog follows not_pending");
  watchdogs.forEach(function (t) { t.fn(); });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "状态不确定的一句",
    "with the event lost, the text is restored to the composer (message not lost)"
  );
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "system"; }),
    "with the event lost, a system notice is given"
  );
}

async function interruptQueuedNotPendingDroppedSettlesAsRestore() {
  // Audit P1 regression: after ⚡ with withdraw=not_pending, the reconcile
  // watchdog keeps the text hostage until a terminal event. A LATE
  // chat:steer_dropped (engine dropped the steer at turn end; the async event
  // lands after the invoke response — the foundation answers NotPending for
  // ids that already settled) is the authoritative "never delivered" answer:
  // it must restore the text like the watchdog expiry does, not silently
  // consume the withdrawn registration (which dismantled both safety nets
  // and lost the message).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-drop"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-drop" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-d1"; };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("迟到 dropped 也要回来的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const result = await bridge.chat.interruptAndSendQueued("chat-zap-drop", queuedId);
  assert.strictEqual(result, true);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no resend on not_pending"
  );
  assert.ok(
    timeouts.some(function (t) { return t.ms === 60000; }),
    "reconcile watchdog armed after not_pending"
  );

  // The dropped event arrives late — before the watchdog fires. It is the
  // reconcile terminal proving non-delivery: text restored + notice, no
  // resend, no bubble.
  harness.emit("chat:steer_dropped", { session_id: "chat-zap-drop", steer_id: "steer-d1" });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "迟到 dropped 也要回来的一句",
    "late dropped after not_pending restores the text (message not lost)"
  );
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "system"; }),
    "a system notice is given"
  );

  // The registration was consumed by the dropped settle: firing the (already
  // cleared) watchdog must not restore a second copy.
  timeouts.filter(function (t) { return t.ms === 60000; }).forEach(function (t) { t.fn(); });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "迟到 dropped 也要回来的一句",
    "no duplicate restore after the registration was consumed"
  );
}

async function interruptQueuedRetiredSteerResends() {
  // Control group: with outcome=retired (withdrawal effective, the engine
  // copy never injects), ⚡ proceeds with cancel + resend as usual.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-retired"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-retired" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-r1"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.withdraw_steer = function () { return "retired"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("撤回后重发的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const result = await bridge.chat.interruptAndSendQueued("chat-zap-retired", queuedId);
  assert.strictEqual(result, true, "zap resend succeeds on retired");
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1, "normal resend on retired");
  assert.strictEqual(chatCalls[0].args.message, "撤回后重发的一句");
}

async function steerChipStaysSubscriptionSafeDuringStream() {
  // Live repro (#308 dev run): the zap gate stored the steer settlement
  // Promise on the queued chip; the subscription snapshot validator only
  // accepts arrays/plain objects/JSON scalars, so every notify() after the
  // queue threw "Subscription state only supports arrays and plain objects"
  // and the streaming UI (text AND thinking) froze until the chip left the
  // queue at settlement, then rendered everything at once. Chips must stay
  // JSON-like — the settlement now lives in a module-side table. A real
  // subscriber forces notify() through the validated snapshot path (the bare
  // harness has no subscribers, which is why this never failed before).
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-substate"), true);
  harness.emit("chat:turn_started", { session_id: "chat-substate" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-sub1"; };

  const snapshots = [];
  const unsubscribe = bridge.state.subscribeMany(["chat"], function (snapshot) {
    snapshots.push(snapshot);
  });

  let threw = null;
  try {
    await bridge.chat.sendMessage("排队后流式不冻结的一句");
    await tick();
    await tick();
    harness.emit("chat:delta", { session_id: "chat-substate", text: "仍在流式" });
    await tick();
    await tick();
  } catch (e) { threw = e; }
  assert.strictEqual(threw, null, "queue + stream must not throw in notify (got: " + (threw && threw.message) + ")");
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (i) { return i.type === "assistant" && i.text === "仍在流式"; }),
    "deltas keep rendering after a busy queue"
  );
  assert.ok(snapshots.length > 0, "subscription snapshots were built and delivered");
  assert.ok(
    snapshots.every(function (s) { return Array.isArray(s.queued); }),
    "queued chips stay JSON-like in every snapshot"
  );
  unsubscribe();
}

async function steerCommittedBubbleIsMidTurnAndHydratesClean() {
  // Steered bubbles carry steeredMidTurn (the conversation projection must
  // not let a mid-turn injection consume a timing record — a natural queue
  // showed a phantom "interrupted" badge), and hydration of the engine-side
  // persisted message must strip the baked <turn_meta> envelope (live repro:
  // the restarted bubble rendered the raw envelope) and re-apply the same
  // marker from the envelope's presence (only steered messages persist one).
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-mid"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-mid" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-mid1"; };

  await bridge.chat.sendMessage("中途注入的一句");
  await tick();
  await tick();
  harness.emit("chat:steer_committed", { session_id: "chat-steer-mid", steer_id: "steer-mid1" });
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  const liveBubble = view.chatItems.find(function (i) {
    return i.type === "user" && i.text === "中途注入的一句";
  });
  assert.ok(liveBubble, "steer settlement renders the user bubble");
  assert.strictEqual(liveBubble.steeredMidTurn, true, "live steer bubble is marked as a mid-turn injection");

  // Hydration replay of the engine-persisted shape (the restart scenario):
  // the steered message carries a baked turn_meta text block that ordinary
  // admissions lack. Switch away and back so switchToSession rebuilds
  // chatItems from disk through rerenderFromMessages.
  const disk = [
    { role: "user", content: [{ type: "text", text: "原始问题" }] },
    { role: "assistant", content: [{ type: "text", text: "第一段回答" }] },
    { role: "user", content: [
      { type: "text", text: "中途注入的一句" },
      { type: "text", text: "<turn_meta>\nCurrent local date: 2026-08-31\n</turn_meta>" },
    ] },
    { role: "assistant", content: [{ type: "text", text: "第二段回答" }] },
  ];
  harness.handlers.load_session = function () {
    return {
      metadata: { id: "chat-steer-mid", title: "Steer", message_count: disk.length },
      transcript_revision: "rev-hydrate",
      messages: disk,
      artifacts: [],
    };
  };
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-hydrate-other"), true);
  await tick();
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-mid"), true);
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  const hydrated = view.chatItems.find(function (i) {
    return i.type === "user" && i.text === "中途注入的一句";
  });
  assert.ok(hydrated, "hydrated steer bubble survives the replay");
  assert.strictEqual(
    hydrated.text.indexOf("<turn_meta>"),
    -1,
    "the baked envelope is stripped from the hydrated bubble"
  );
  assert.strictEqual(hydrated.steeredMidTurn, true, "hydration re-applies the mid-turn marker from the envelope");
  const ordinary = view.chatItems.find(function (i) {
    return i.type === "user" && i.text === "原始问题";
  });
  assert.ok(ordinary, "ordinary messages hydrate normally");
  assert.notStrictEqual(ordinary.steeredMidTurn, true, "ordinary admissions are not marked as steered");
}

async function zapOnNotBackfilledSteerWaitsThenWithdrawsAndResends() {
  // Eighth-review MAJOR regression: ⚡ on a chip whose steer_chat invoke is
  // still in flight must NOT cancel+resend before the engine-side fate is
  // known — a steer parked by the zap's own keepInbox cancel would commit at
  // the new turn's first drain and deliver the same message twice (display
  // dedup does not cover model input). The zap now waits for the settlement,
  // withdraws with outcome gating, and only then resends.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-inflight"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-inflight" });
  await tick();
  let resolveSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (resolve) { resolveSteer = resolve; });
  };
  harness.handlers.withdraw_steer = function () { return "retired"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("还在途的一句话");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  assert.notStrictEqual(resolveSteer, null, "the steer invoke is in flight (deferred)");

  const zap = bridge.chat.interruptAndSendQueued("chat-zap-inflight", queuedId);
  await tick();
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "no cancel while the steer invoke is unsettled"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no resend while the steer invoke is unsettled"
  );

  resolveSteer("steer-g1");
  const result = await zap;
  await tick();
  assert.strictEqual(result, true, "zap completes after the gated withdrawal");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    1,
    "the zap withdraws the settled steer itself (outcome-gated)"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    1,
    "the interrupt runs after the withdrawal came back retired"
  );
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1, "exactly one resend (no duplicate delivery)");
  assert.strictEqual(chatCalls[0].args.message, "还在途的一句话");
}

async function zapOnNotBackfilledSteerNotPendingSkipsResend() {
  // Companion to the in-flight gate: if the settled steer already committed
  // (withdraw answers not_pending), the zap must not resend — the message is
  // already in the engine transcript and the bubble settles from the event.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-inflight-np"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-inflight-np" });
  await tick();
  let resolveSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (resolve) { resolveSteer = resolve; });
  };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("已提交的一句话");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const zap = bridge.chat.interruptAndSendQueued("chat-zap-inflight-np", queuedId);
  await tick();
  resolveSteer("steer-g2");
  const result = await zap;
  await tick();
  assert.strictEqual(result, true);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no resend when the settled steer turns out not_pending"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "no interrupt either: the message is already delivered"
  );
}

async function zapOnStashedDroppedRestoresTextImmediately() {
  // r13 review P2: the dropped event can land while the steer_chat invoke is
  // still pending (the engine discards the steer at once; the event is
  // stashed because the chip has no backfilled id). When the zap then learns
  // withdraw=not_pending, the stash already holds the authoritative
  // "never delivered" terminal — the text must be restored immediately, not
  // held hostage by the 60s reconcile watchdog.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-stash-drop"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-stash-drop" });
  await tick();
  let resolveSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (resolve) { resolveSteer = resolve; });
  };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("stash 里已有 dropped 的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const zap = bridge.chat.interruptAndSendQueued("chat-zap-stash-drop", queuedId);
  await tick();
  // The engine drops the steer before the invoke resolves: the event is
  // stashed (the chip cannot match an id it does not have yet).
  harness.emit("chat:steer_dropped", { session_id: "chat-zap-stash-drop", steer_id: "steer-sd1" });
  await tick();
  resolveSteer("steer-sd1");
  const result = await zap;
  await tick();
  assert.strictEqual(result, true);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no resend when the stash already holds the dropped terminal"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "stash 里已有 dropped 的一句",
    "the stashed dropped proof restores the text immediately (no 60s watchdog wait)"
  );
  assert.ok(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems.some(function (item) { return item.type === "system"; }),
    "a failure notice accompanies the restore"
  );
  // Firing the never-armed reconcile timers must not produce a second
  // restore or a late bubble.
  timeouts.filter(function (t) { return t.ms === 60000; }).forEach(function (t) { t.fn(); });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "stash 里已有 dropped 的一句",
    "no duplicate restore after the immediate settlement"
  );
}

async function transcriptFallbackSkipsSteerIdChips() {
  // r13 review P2: the transcript_committed fallback settles only legacy
  // steered chips (no engine-side id). A queue holding only steer_id chips
  // settles authoritatively via chat:steer_committed — the fallback must not
  // pay a full load_session snapshot on every transcript commit.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-fallback-skip"), true);
  harness.emit("chat:turn_started", { session_id: "chat-fallback-skip" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-fs1"; };
  await bridge.chat.sendMessage("带 id 的排队一句");
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 1,
    "the steered chip is queued"
  );
  const loadsBefore = harness.calls.filter(function (call) { return call.cmd === "load_session"; }).length;

  await harness.emit("chat:transcript_committed", { session_id: "chat-fallback-skip", transcript_revision: "rev-fs1" });
  await tick();
  await tick();
  const loadsAfter = harness.calls.filter(function (call) { return call.cmd === "load_session"; }).length;
  assert.strictEqual(loadsAfter, loadsBefore,
    "steer_id chips must not trigger the transcript fallback's load_session snapshot");
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 1,
    "the chip stays queued awaiting its authoritative steer_committed"
  );
}

async function zapOnSteerInvokeTimeoutRestoresTextWithoutSend() {
  // Timeout leg of the in-flight gate: when the steer_chat invoke times out
  // during a zap, the delivery state is unproven — the text is restored to
  // the composer with a notice and nothing is sent (never blindly send).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-inflight-to"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-inflight-to" });
  await tick();
  harness.handlers.steer_chat = function () { return new Promise(function () {}); };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("超时未决的一句话");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  const zap = bridge.chat.interruptAndSendQueued("chat-zap-inflight-to", queuedId);
  await tick();
  // Fire the steer invoke's 25s transport timeout.
  timeouts.filter(function (t) { return t.ms === 25000; }).forEach(function (t) { t.fn(); });
  const result = await zap;
  await tick();
  await tick();
  assert.strictEqual(result, true, "the zap settles without resending");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "timeout is not proof of delivery — no blind resend"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "超时未决的一句话",
    "the text is restored to the composer (message not lost)"
  );
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "system"; }),
    "an explicit notice replaces the silent drop"
  );
}

async function secondZapWhileInterruptInFlightIsRejectedWithNotice() {
  // Concurrency P2 → entry guard regression: a second ⚡ while one interrupt
  // is in flight must be rejected before touching the queue — an overlapping
  // cancel_generation could claim the first zap's freshly started turn, and
  // flushQueued could slip a chip between the two interrupts.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-guard"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-guard" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-h1"; };
  harness.handlers.withdraw_steer = function () { return "retired"; };
  let resolveCancel = null;
  harness.handlers.cancel_generation = function () {
    return new Promise(function (resolve) { resolveCancel = resolve; });
  };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("第一句");
  await bridge.chat.sendMessage("第二句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 2, "two chips queued");
  const firstId = view.queued[0].id;
  const secondId = view.queued[1].id;

  const firstZap = bridge.chat.interruptAndSendQueued("chat-zap-guard", firstId);
  await tick();
  assert.notStrictEqual(resolveCancel, null, "the first zap is parked in its cancel");

  const secondResult = await bridge.chat.interruptAndSendQueued("chat-zap-guard", secondId);
  assert.strictEqual(secondResult, false, "the overlapping zap is rejected");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    1,
    "only one cancel_generation is in flight"
  );
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the rejected zap leaves its chip queued");
  assert.strictEqual(view.queued[0].id, secondId, "the surviving chip is the second one");
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "system"; }),
    "the rejection is surfaced as a notice, not silence"
  );

  resolveCancel({ terminal: true, generation: 1 });
  assert.strictEqual(await firstZap, true, "the first zap completes normally");
}

async function steerFailureNoticeSuppressedWhenChipTakenByX() {
  // Eighth-review MINOR regression: onSteerFailure's notice claimed "your
  // text was restored to the input" even when the chip had already been
  // taken by ×/⚡ (text deliberately discarded / owned by the zap) — the
  // notice must only fire while this callback still owns the chip.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-notice"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-notice" });
  await tick();
  let rejectSteer = null;
  harness.handlers.steer_chat = function () {
    return new Promise(function (_resolve, reject) { rejectSteer = reject; });
  };

  await bridge.chat.sendMessage("将被撤销的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;
  bridge.chat.removeQueued(queuedId);
  await tick();
  rejectSteer(new Error("engine gone"));
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(
    view.chatItems.filter(function (item) { return item.type === "system"; }).length,
    0,
    "no false 'text restored' notice after a deliberate × removal"
  );

  // Control: the same failure while the chip is untouched does notify.
  await bridge.chat.sendMessage("正常失败的一句");
  await tick();
  rejectSteer(new Error("engine gone"));
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "system"; }),
    "the notice still fires when the callback owns the chip"
  );
}

async function transcriptFallbackTailScanTerminatesWithoutEnoughUserTail() {
  // P0 infinite-loop regression (sixth review round): the legacy fallback
  // (chat-events.js transcript_committed) tail-scan loop used i++ (should be
  // i--) — when the last 16 snapshot entries hold fewer user messages than
  // the queue length, the loop scans up into undefined forever, never filling
  // tailCandidates and freezing the webview main thread permanently. Build
  // two legacy steered chips + a snapshot whose tail has only one historical
  // user message: before the fix this scenario always dead-looped (this test
  // finishing proves the fix), and the queue-head chip fails the same-text
  // check against the history, so it must not be drained by mistake.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.handlers.steer_chat = function () { return null; }; // legacy: no steerId
  const disk = [
    { role: "user", content: [{ type: "text", text: "原问题" }] },
    { role: "assistant", content: [{ type: "text", text: "旧回答" }] },
  ];
  harness.handlers.load_session = function () {
    return {
      metadata: { id: "chat-tail-scan", title: "Tail", message_count: disk.length },
      transcript_revision: "rev-live",
      messages: disk,
      artifacts: [],
    };
  };
  assert.strictEqual(await bridge.sessions.switchToSession("chat-tail-scan"), true);
  harness.emit("chat:turn_started", { session_id: "chat-tail-scan" });
  await tick();

  await bridge.chat.sendMessage("排队甲");
  await bridge.chat.sendMessage("排队乙");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 2, "two legacy steered chips in the queue overlay");
  assert.strictEqual(view.queued[0].steered, true);
  assert.strictEqual(view.queued[0].steerId, null, "legacy backends do not backfill steerId");

  // The transcript grows but the addition is an assistant message (the
  // injection is not persisted yet): the last 16 entries hold only 1 user
  // (the historical one) < queue length 2 — the i++ implementation scans
  // into undefined and never terminates; after the fix the backwards scan
  // terminates normally, and since the head chip text differs from the
  // historical one, the same-text check fails.
  disk.push({ role: "assistant", content: [{ type: "text", text: "另一句模型输出" }] });
  await harness.emit("chat:transcript_committed", { session_id: "chat-tail-scan", transcript_revision: "rev-t1" });
  await tick();
  await tick();

  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 2, "same-text check fails: the chip must not be drained by mistake");
  assert.strictEqual(view.queued[0].steered, true, "the chip stays steered awaiting authoritative settlement");
  assert.ok(
    !view.chatItems.some(function (item) { return item.type === "user" && item.text === "排队甲"; }),
    "a mistaken drain would render a user bubble — none may appear here"
  );
}

async function steerDroppedByEngineRestoresDraftText() {
  // Engine-initiated drop (sixth review round): the chip is still queued
  // when chat:steer_dropped arrives (including ⏹ stop clearing un-injected
  // steers) — besides removing the chip + the steerDropped notice, the text
  // must be restored to the composer draft; every other failure path (steer
  // failure / watchdog / zap degrade) hands the text back, and an engine drop
  // must not be the only branch that makes the user retype.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-dropped"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-dropped" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-d1"; };

  await bridge.chat.sendMessage("被引擎丢弃的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.strictEqual(view.queued[0].steerId, "steer-d1", "steerId backfilled");
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "",
    "the composer is cleared after the busy steer send"
  );

  await harness.emit("chat:steer_dropped", { session_id: "chat-steer-dropped", steer_id: "steer-d1" });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "the drop settlement removes the chip");
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "被引擎丢弃的一句",
    "with an empty composer the text is restored to the draft (no retyping)"
  );
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("排队消息未送达");
    }),
    "a steerDropped system notice is given"
  );
}

async function steerSettleWatchdogNotPendingRemovesChipWithoutResend() {
  // Watchdog not_pending (sixth review round): the settle watchdog fires
  // after 60s and the withdraw_steer await returns not_pending = the steer
  // had just committed but the event was lost — the old implementation always
  // degraded the chip and the flushQueued resend would duplicate delivery.
  // Now the chip is removed + the draft restored + a steerFailed notice, and
  // invoke("chat") resend never happens; retired keeps the degrade semantics
  // (covered by steerSettleWatchdogDegradesStuckChip), and since re-review #3
  // Err (engine reclaimed) likewise restores the draft without auto-resend
  // (steerSettleWatchdogEngineErrRestores).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-wd-np"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-wd-np" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-np1"; };
  harness.handlers.withdraw_steer = function () { return "not_pending"; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("看门狗不确定的一句");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1);
  assert.strictEqual(view.queued[0].steerId, "steer-np1");

  // Settle events never arrive → the watchdog fires: withdraw reports
  // not_pending → remove the chip.
  const watchdog = timeouts.find(function (t) { return t.ms === 60000; });
  assert.ok(watchdog, "60s settle watchdog armed after steerId backfill");
  watchdog.fn();
  await tick();
  await tick();
  await tick();

  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "not_pending: chip removed (not degraded in the queue)");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "not_pending must not degrade and resend (already committed; a resend duplicates delivery)"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "看门狗不确定的一句",
    "text restored to the draft; an uncertain message is not treated as delivered"
  );
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("插队失败");
    }),
    "a steerFailed system notice is given"
  );
}

async function steerSettleWatchdogEngineErrRestoresWithoutResend() {
  // Re-review #3 / self-review P1-3: when the settle watchdog fires and
  // withdraw_steer REJECTS (engine reclaimed — forwarder aborted, session
  // evicted), the old mapping degraded the chip and flushed it, silently
  // resending a ~minute-old message into a cold-started engine (possibly in
  // an unwatched background session). Err must restore the text to the owning
  // session instead — no automatic resend.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-wd-err"), true);
  harness.emit("chat:turn_started", { session_id: "chat-wd-err" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-err1"; };
  harness.handlers.withdraw_steer = function () {
    return Promise.reject(new Error("engine reclaimed"));
  };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("回收前排队的一句");
  await tick();
  await tick();
  const epochBefore = bridge.state.getMany(['sessions']).draftEpoch;

  const watchdog = timeouts.find(function (t) { return t.ms === 60000; });
  assert.ok(watchdog, "60s settle watchdog armed after steerId backfill");
  watchdog.fn();
  await tick();
  await tick();
  await tick();

  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "Err (engine reclaimed): chip removed, not degraded in the queue");
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "回收前排队的一句",
    "text restored to the owning session's draft"
  );
  assert.ok(
    bridge.state.getMany(['sessions']).draftEpoch > epochBefore,
    "the restore takes the observable path (draftEpoch bump), not a store-only silent write"
  );
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("插队失败");
    }),
    "a steerFailed system notice is given"
  );
  // Turn settles later: the restored chip must NOT be auto-resent.
  harness.emit("chat:done", { session_id: "chat-wd-err", generation: 2 });
  await tick();
  await tick();
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "the Err path never auto-resends a stale message (resending is the user's call)"
  );
}

async function steerSettleWatchdogWithdrawTimeoutRestoresWithoutResend() {
  // JensenChen28 review #2: a timed-out withdraw_steer is NOT "retired" — an
  // unresolved withdrawal proves nothing (the steer may already be committed
  // while only the response path is wedged), so degrading + flushing would
  // risk double delivery. The watchdog's 25s transport race must keep the
  // timeout distinct: remove the chip, restore the text, never auto-resend.
  // A late committed still renders the bubble through the withdrawn
  // registration.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-wd-hang"), true);
  harness.emit("chat:turn_started", { session_id: "chat-wd-hang" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-hang1"; };
  harness.handlers.withdraw_steer = function () {
    return new Promise(function () {}); // wedged: never settles
  };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("卡死看门狗里的一句");
  await tick();
  await tick();
  const epochBefore = bridge.state.getMany(['sessions']).draftEpoch;

  const watchdog = timeouts.find(function (t) { return t.ms === 60000; });
  assert.ok(watchdog, "60s settle watchdog armed after steerId backfill");
  watchdog.fn();
  await tick();
  await tick();

  // Withdraw race armed by the watchdog; drive its 25s transport timeout
  // (the LAST 25000ms timer — earlier ones belong to the settled steer race).
  const withdrawTimers = timeouts.filter(function (t) { return t.ms === 25000; });
  const withdrawTimer = withdrawTimers[withdrawTimers.length - 1];
  assert.ok(withdrawTimer, "the watchdog withdraw await has a 25s transport timeout");
  withdrawTimer.fn();
  await tick();
  await tick();
  await tick();

  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "withdrawal timeout removes the chip (uncertain state must not auto-send)");
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "卡死看门狗里的一句",
    "withdrawal timeout restores the text to the owning session"
  );
  assert.ok(
    bridge.state.getMany(['sessions']).draftEpoch > epochBefore,
    "the restore takes the observable path (draftEpoch bump)"
  );

  // The turn settles later: nothing may be auto-resent on an unresolved withdrawal.
  harness.emit("chat:done", { session_id: "chat-wd-hang", generation: 2 });
  await tick();
  await tick();
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "withdrawal timeout never auto-resends (the steer may already be committed)"
  );

  // Unresolved withdrawal followed by a LATE committed: the engine wins, the
  // withdrawn registration renders the bubble — no resend, no second notice.
  harness.emit("chat:steer_committed", { session_id: "chat-wd-hang", steer_id: "steer-hang1" });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "user" && item.text === "卡死看门狗里的一句";
    }),
    "late committed after an unresolved withdrawal renders the bubble"
  );
}

async function interruptQueuedWithdrawTimeoutWaitsForReconcile() {
  // JensenChen28 review #2 (zap path): ⚡ pulls the chip out of the queue
  // BEFORE awaiting withdraw_steer; when the withdrawal times out, its state
  // is unproven — the steer may already be committed while only the response
  // path is wedged. The zap must NOT proceed to cancel + resend; it defers to
  // the reconcile watchdog (committed → bubble / dropped → silent / event
  // lost → restore the text with a notice after 60s).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-wd-hang"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-wd-hang" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-zap-h1"; };
  harness.handlers.withdraw_steer = function () {
    return new Promise(function () {}); // wedged: never settles
  };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("⚡ 撤回卡死也要发出的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  let result = null;
  const p = bridge.chat
    .interruptAndSendQueued("chat-zap-wd-hang", queuedId)
    .then(function (r) { result = r; }, function (e) { result = e; });
  await tick();
  await tick();

  // Drive the withdraw transport timeout (the LAST 25000ms timer — the settled
  // steer race timer lingers because the harness clearTimeout is a no-op).
  const withdrawTimers = timeouts.filter(function (t) { return t.ms === 25000; });
  const withdrawTimer = withdrawTimers[withdrawTimers.length - 1];
  assert.ok(withdrawTimer, "the zap withdraw await has a 25s transport timeout");
  withdrawTimer.fn();
  await withStallGuard(p, "zap withdraw timeout failed to settle into the reconcile path");
  assert.strictEqual(result, true, "the zap is handled without a resend (uncertain withdrawal)");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "withdrawal timeout must not interrupt the running turn"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "withdrawal timeout must not resend (the steer may already be committed)"
  );

  // Reconcile watchdog armed; the reconciling event never arrives (engine
  // reclaim) → 60s later the text is restored with a notice.
  const reconcileTimers = timeouts.filter(function (t) { return t.ms === 60000; });
  assert.ok(reconcileTimers.length > 0, "a 60s reconcile watchdog follows the unresolved withdrawal");
  reconcileTimers.forEach(function (t) { t.fn(); });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "⚡ 撤回卡死也要发出的一句",
    "with the reconciling event lost, the text is restored to the composer"
  );
}

async function interruptQueuedWithdrawRejectionWaitsForReconcile() {
  // zhuowp re-review P1-1 (zap path): the chip has a BACKFILLED steer id (the
  // engine accepted the steer), and withdraw_steer REJECTS because that engine
  // was reclaimed. The rejection is ambiguous — the engine may have committed
  // the steer into the persisted transcript before dying — so it must NOT be
  // treated as "retired". No cancel, no chat resend; the reconcile watchdog
  // owns the outcome (a late committed renders the bubble and consumes the
  // watchdog; nothing arrives → the text is restored after 60s).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-reject"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-reject" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-rj1"; };
  harness.handlers.withdraw_steer = function () {
    return Promise.reject(new Error("engine reclaimed after accepting the steer"));
  };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("引擎回收后撤回被拒的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  let result = null;
  const p = bridge.chat
    .interruptAndSendQueued("chat-zap-reject", queuedId)
    .then(function (r) { result = r; }, function (e) { result = e; });
  await withStallGuard(p, "zap withdraw rejection failed to settle into the reconcile path");
  assert.strictEqual(result, true, "the zap is handled without a resend (engine gone, delivery state ambiguous)");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "withdraw_steer"; }).length,
    1,
    "the withdrawal was attempted"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "cancel_generation"; }).length,
    0,
    "a rejected withdrawal must not interrupt the running turn"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "a rejected withdrawal must not resend (the reclaimed engine may have committed the steer)"
  );

  // Reconcile direction A — the engine did commit before dying: the late
  // committed event renders the bubble through the withdrawn registration and
  // consumes the reconcile watchdog (no composer restore alongside).
  harness.emit("chat:steer_committed", { session_id: "chat-zap-reject", steer_id: "steer-rj1" });
  await tick();
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "user" && item.text === "引擎回收后撤回被拒的一句";
    }),
    "a late committed after a rejected withdrawal renders the bubble"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "",
    "engine truth wins: no text restore next to the rendered bubble"
  );
  // The already-consumed watchdog must no-op (no duplicate restore/notice).
  timeouts.filter(function (t) { return t.ms === 60000; }).forEach(function (t) { t.fn(); });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "",
    "the consumed reconcile watchdog no-ops"
  );
}

async function steerDropRestoresAccumulateAcrossChips() {
  // Self-review P0 / re-review #1: two steered chips dropped in the same tick
  // (⏹ clears the un-injected inbox) must BOTH survive. The old empty-check
  // restore wrote the first text store-only (invisible — the composer only
  // re-reads on [activeSessionId, draftEpoch]) and the second chip's prefill
  // write-through then destroyed it. restoreSteerText appends with a "\n"
  // separator at the store level and bumps draftEpoch once per restore.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-drop-acc"), true);
  harness.emit("chat:turn_started", { session_id: "chat-drop-acc" });
  await tick();
  let steerSeq = 0;
  harness.handlers.steer_chat = function () {
    steerSeq += 1;
    return "steer-acc-" + steerSeq;
  };

  await bridge.chat.sendMessage("第一条被丢弃的");
  await bridge.chat.sendMessage("第二条被丢弃的");
  await tick();
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 2, "two steered chips in the queue overlay");
  const epochBefore = view.draftEpoch;

  // Both drops arrive in the same tick (⏹ clears the whole pending inbox).
  harness.emit("chat:steer_dropped", { session_id: "chat-drop-acc", steer_id: "steer-acc-1" });
  harness.emit("chat:steer_dropped", { session_id: "chat-drop-acc", steer_id: "steer-acc-2" });
  await tick();
  await tick();

  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "both chips are removed");
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "第一条被丢弃的\n第二条被丢弃的",
    "both texts are restored and accumulate newline-separated (the first must not be clobbered by the second)"
  );
  assert.ok(
    view.draftEpoch >= epochBefore + 1,
    "the restore takes the observable path: the draftEpoch bump makes ChatView re-read the draft"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerPrefill.text,
    "",
    "the restore must not use the global prefill channel (its write-through would clobber the first text in the store)"
  );
}

async function steerDropRestoresToOwningBackgroundSession() {
  // Self-review P0 / re-review #1 (background isolation): a steer dropped
  // while its owning session is in the background must restore into THAT
  // session's buffer only. The old path went through the global composer
  // draft/prefill channel and could leak background text into the active
  // session's composer.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-drop"), true);
  harness.emit("chat:turn_started", { session_id: "chat-bg-drop" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-bg-1"; };

  await bridge.chat.sendMessage("后台被丢弃的一句");
  await tick();
  await tick();
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 1);

  // Switch away, then the engine drops the background session's steer.
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-drop-other"), true);
  await tick();
  await bridge.chat.setComposerDraft("前台正在打的字");
  harness.emit("chat:steer_dropped", { session_id: "chat-bg-drop", steer_id: "steer-bg-1" });
  await tick();
  await tick();

  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "前台正在打的字",
    "a background session's restore must not write into the active session's composer"
  );
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerPrefill.text,
    "",
    "a background restore must not use the global prefill channel"
  );

  // Switch back: the owning session's draft carries the restored text.
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-drop"), true);
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "后台被丢弃的一句",
    "after switching back to the owning session the restored text is still there (session-buffer restore)"
  );
}

async function prefillRecoveryAppendFlagContract() {
  // Re-review #4: prefillComposer keeps REPLACE semantics for template /
  // navigation entries (no flag) and exposes an explicit append mode for
  // failure recovery (flag=true, separator-joined by ChatView). Locks the
  // bridge-level contract so the modes cannot silently merge again.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-prefill-flag"), true);
  bridge.chat.prefillComposer("模板整体替换");
  let prefill = bridge.state.getMany(['chat']).composerPrefill;
  assert.strictEqual(prefill.text, "模板整体替换");
  assert.strictEqual(prefill.append, false, "default (template/navigation entries) keeps whole-draft replacement semantics");

  bridge.chat.prefillComposer("失败恢复追加", true);
  prefill = bridge.state.getMany(['chat']).composerPrefill;
  assert.strictEqual(prefill.text, "失败恢复追加");
  assert.strictEqual(prefill.append, true, "the failure-recovery entry carries explicit append semantics");
}

async function interruptQueuedCancelInvokeHangRestoresChip() {
  // Cancel invoke transport timeout (sixth review round), zap path: a
  // wedged engine (turn_lock held, not draining) never settles
  // cancel_generation — the old implementation's await hung forever:
  // interruptInFlight never cleared (flushQueued yields) and the chip was
  // already taken out of the queue before the call, so the recovery catch
  // never ran → silent message loss. The 25s timeout must fail explicitly,
  // restore the chip to the queue, and clean interruptInFlight in finally.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-zap-cancel-hang"), true);
  harness.emit("chat:turn_started", { session_id: "chat-zap-cancel-hang" });
  await tick();
  harness.handlers.steer_chat = function () { return "steer-h1"; };
  harness.handlers.withdraw_steer = function () { return "retired"; };
  harness.handlers.cancel_generation = function () {
    return new Promise(function () { /* engine wedged: never settles */ });
  };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("卡在 cancel 的一句");
  await tick();
  await tick();
  const queuedId = bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued[0].id;

  let outcome = null;
  const p = bridge.chat
    .interruptAndSendQueued("chat-zap-cancel-hang", queuedId)
    .then(function (r) { outcome = r; });
  await tick();
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length,
    0,
    "the chip is already out of the queue when ⚡ is called (waiting on cancel)"
  );

  // 25s transport timeout (the steer 25s timer settled long ago,
  // re-firing is harmless): cancel counts as failed → interruptAndSend
  // throws → the ⚡ catch restores the chip to the queue.
  const cancelTimers = timeouts.filter(function (t) { return t.ms === 25000; });
  assert.ok(cancelTimers.length > 0, "the cancel invoke has a 25s transport fallback");
  cancelTimers.forEach(function (t) { t.fn(); });
  await p;
  await tick();
  await tick();
  assert.strictEqual(outcome, false, "⚡ fails explicitly (no fake success)");
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the chip is restored to the queue (message not lost)");
  assert.strictEqual(view.queued[0].steered, false, "the restored chip is degraded to plain local queuing");
  assert.strictEqual(view.queued[0].text, "卡在 cancel 的一句");
  assert.ok(
    view.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("插队发送失败");
    }),
    "an interruptQueuedFailed system notice is given"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "session still busy: no premature send after recovery"
  );

  // After the turn ends, the chat:done flush must consume the restored
  // chip — which also proves interruptInFlight is cleared (flushQueued
  // yields to interruptInFlight), i.e. interruptAndSend's finally really ran
  // after the timeout throw.
  harness.emit("chat:done", { session_id: "chat-zap-cancel-hang", generation: 1 });
  await tick();
  await tick();
  await tick();
  const chatCalls = harness.calls.filter(function (call) { return call.cmd === "chat"; });
  assert.strictEqual(chatCalls.length, 1, "with interruptInFlight cleared, the flush consumes the restored chip");
  assert.strictEqual(chatCalls[0].args.message, "卡在 cancel 的一句");
}

async function interruptAndSendCancelInvokeTimeoutRejects() {
  // Cancel invoke transport timeout (sixth review round), public-API
  // semantics: bridge.chat.interruptAndSend must reject explicitly at 25s
  // (rather than hang forever) when cancel_generation never settles, and
  // must not attempt to send. Ordinary cancel errors keep the old behavior
  // (warn + outcome=null, continue), covered by the existing interrupt
  // tests.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-interrupt-cancel-hang"), true);
  harness.emit("chat:turn_started", { session_id: "chat-interrupt-cancel-hang" });
  await tick();
  harness.handlers.cancel_generation = function () {
    return new Promise(function () { /* never settles */ });
  };
  harness.handlers.chat = function () { return "ok"; };

  let outcome = null;
  const p = bridge.chat
    .interruptAndSend("chat-interrupt-cancel-hang", "卡在 cancel 的直发", null, [], null, false)
    .then(function () { outcome = "sent"; }, function (e) { outcome = e; });
  await tick();
  await tick();
  await tick();
  const cancelTimer = timeouts.find(function (t) { return t.ms === 25000; });
  assert.ok(cancelTimer, "the cancel invoke has a 25s transport fallback");
  cancelTimer.fn();
  await p;
  assert.ok(
    outcome && typeof outcome.message === "string" && outcome.message.includes("cancel_generation timed out"),
    "a cancel transport timeout must reject explicitly (the caller recovers the message from it)"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "no send attempt while the cancel is unfinished"
  );
}

async function mainPathSendFailureRejectsToCaller() {
  // Fifth review round leftover regression: a non-busy main-path doSendFor
  // failure must reject to the caller (ChatView has cleared the composer and
  // recovers the text from the rejection); the error must not be swallowed
  // into a fake success.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-main-fail"), true);
  harness.handlers.chat = function () { throw new Error("reserve boom"); };

  let outcome = null;
  await bridge.chat.sendMessage("主路径失败的一句").then(
    function () { outcome = "resolved"; },
    function (e) { outcome = e; }
  );
  assert.ok(
    outcome && typeof outcome.message === "string" && outcome.message.includes("reserve boom"),
    "a main-path failure must reject (the caller restores the composer from it)"
  );
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "a failure leaves no queue leftover");
  assert.strictEqual(view.busy, false, "busy resets after the failure");
}

async function steerTimeoutDoesNotClobberFreshInput() {
  // Regression: the steer failure recovery must not unconditionally
  // overwrite the composer — the invoke can take up to 25s to time out and
  // anything the user retyped meanwhile must survive. With a non-empty
  // composer the recovery degrades the chip to a plain queued entry (the
  // text rides the queue instead of the composer).
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-steer-clobber"), true);
  harness.emit("chat:turn_started", { session_id: "chat-steer-clobber" });
  await tick();
  harness.handlers.steer_chat = function () {
    return new Promise(function () {}); // never settles
  };

  await bridge.chat.sendMessage("超时前已发出去的一句");
  await tick();
  await tick();
  // The user starts retyping during the wait.
  bridge.chat.setComposerDraft("等待时新打的半句");

  const steerTimer = timeouts.find(function (t) { return t.ms === 25000; });
  assert.ok(steerTimer, "the steer invoke must have a 25s fallback timeout");
  steerTimer.fn();
  await tick();
  await tick();

  assert.strictEqual(
    bridge.state.getMany(['chat']).composerDraft,
    "等待时新打的半句",
    "timeout recovery must not overwrite fresh input typed during the wait"
  );
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "with a non-empty composer the chip is degraded and kept in the queue (text not lost)");
  assert.strictEqual(view.queued[0].steered, false, "degraded to non-steered, no longer blocking flushQueued");
  // The chip is degraded to plain local queuing and can still be
  // withdrawn (the × exit stays available).
  bridge.chat.removeQueued(view.queued[0].id);
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "× removes the degraded chip normally");
}

async function steerTimeoutWhileSwitchedAwayUnblocksBackgroundQueue() {
  // Regression: the user switches sessions while the steer is in flight →
  // the timeout recovery must route by sid to the original session's queue
  // and degrade the hanging chip; otherwise the chip (steered:true) sticks
  // at the background session's queue head forever, flushQueued yields, and
  // every queued message in that session starves.
  const timeouts = [];
  const harness = createBridgeHarness(null, {
    setTimeout: function (fn, ms) {
      timeouts.push({ fn, ms });
      return timeouts.length;
    },
    clearTimeout: function () {},
  });
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-steer"), true);
  harness.emit("chat:turn_started", { session_id: "chat-bg-steer" });
  await tick();
  harness.handlers.steer_chat = function () {
    return new Promise(function () {}); // never settles
  };
  harness.handlers.cancel_generation = function () { return { terminal: true, generation: 1 }; };
  harness.handlers.chat = function () { return "ok"; };

  await bridge.chat.sendMessage("切走前注入的一句");
  await tick();
  await tick();
  // Steer in flight: switch to another session (load_session builds a new buffer).
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-other"), true);
  await tick();
  assert.strictEqual(bridge.state.get("sessions").activeSessionId, "chat-bg-other");

  const steerTimer = timeouts.find(function (t) { return t.ms === 25000; });
  assert.ok(steerTimer, "the steer invoke must have a 25s fallback timeout");
  steerTimer.fn();
  await tick();
  await tick();

  // The original session's background queue: the chip must be degraded and
  // held because transport timeout leaves delivery unproven. The new
  // session's composer stays untouched.
  const other = bridge.state.getMany(['chat']);
  assert.strictEqual(other.composerDraft, "", "recovery must not write the old session's text into the active session's composer");
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-steer"), true);
  await tick();
  let view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "the chip stays in the original session's queue");
  assert.strictEqual(view.queued[0].steered, false, "after the timeout recovery the chip is degraded to non-steered");
  assert.strictEqual(view.queued[0].unconfirmed, true, "the transport-timeout chip is held for explicit user settlement");

  // A later turn terminal must not auto-resend the unconfirmed chip. An
  // explicit edit resolves the hold and releases it to the idle queue drain.
  harness.emit("chat:done", { session_id: "chat-bg-steer", generation: 1 });
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 1, "chat:done preserves the unconfirmed chip instead of duplicating delivery");
  assert.strictEqual(harness.calls.filter(function (call) { return call.cmd === "chat"; }).length, 0);
  assert.strictEqual(await bridge.chat.editQueued("chat-bg-steer", view.queued[0].id, "用户确认后重发"), true);
  await tick();
  await tick();
  view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "explicit user release drains the held chip");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    1,
    "the explicitly released chip is sent once"
  );
}

async function transcriptFallbackRecoversAfterCompactionShrink() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  // Legacy backend: steer_chat returns nothing → chip has no steerId;
  // falls back to transcript counting.
  harness.handlers.steer_chat = function () { return null; };
  let disk = [
    { role: "user", content: [{ type: "text", text: "原问题" }] },
    { role: "assistant", content: [{ type: "text", text: "旧回答" }] },
  ];
  harness.handlers.load_session = function () {
    return {
      metadata: { id: "chat-compact-fallback", title: "Compact", message_count: disk.length },
      transcript_revision: "rev-live",
      messages: disk,
      artifacts: [],
    };
  };
  assert.strictEqual(await bridge.sessions.switchToSession("chat-compact-fallback"), true);
  harness.emit("chat:turn_started", { session_id: "chat-compact-fallback" });
  await tick();

  await bridge.chat.sendMessage("兜底恢复甲");
  disk.push({ role: "user", content: [{ type: "text", text: "兜底恢复甲" }] });
  harness.emit("chat:transcript_committed", { session_id: "chat-compact-fallback", transcript_revision: "rev-c1" });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length,
    0,
    "legacy fallback drains the first chip"
  );

  // Compaction: the on-disk transcript shrinks (3 → 1); the baseline must
  // reset with it.
  await bridge.chat.sendMessage("兜底恢复乙");
  disk = [{ role: "user", content: [{ type: "text", text: "[compaction summary]" }] }];
  harness.emit("chat:transcript_committed", { session_id: "chat-compact-fallback", transcript_revision: "rev-c2" });
  await tick();
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length,
    1,
    "shrink commit only resets the baseline, no false drain"
  );

  // The engine keeps delivering after the shrink: the fallback must
  // resume (a monotonic lastSeenMessageCount would stay dead forever).
  disk.push({ role: "user", content: [{ type: "text", text: "兜底恢复乙" }] });
  harness.emit("chat:transcript_committed", { session_id: "chat-compact-fallback", transcript_revision: "rev-c3" });
  await tick();
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "the fallback resumes draining after the compaction shrink");
  assert.ok(
    view.chatItems.some(function (item) { return item.type === "user" && item.text === "兜底恢复乙"; }),
    "post-compaction fallback turns the chip into a user bubble"
  );
}

async function transcriptFallbackRoutesByEventSessionNotActiveQueue() {
  // R4 regression (PR #308 fifth review round): the legacy fallback's
  // entry guard must route by the event's sid — the old implementation read
  // the active session's state.queued and returned wholesale when the user
  // had switched away after the steer (active queue empty), leaving the
  // background session's legacy chip hanging and blocking flushQueued's
  // queue head.
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.handlers.steer_chat = function () { return null; }; // legacy: no steerId
  const disk = [
    { role: "user", content: [{ type: "text", text: "背景问题" }] },
  ];
  harness.handlers.load_session = function () {
    return {
      metadata: { id: "chat-bg-fallback", title: "Bg", message_count: disk.length },
      transcript_revision: "rev-live",
      messages: disk,
      artifacts: [],
    };
  };
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-fallback"), true);
  harness.emit("chat:turn_started", { session_id: "chat-bg-fallback" });
  await tick();

  await bridge.chat.sendMessage("后台兜底消息");
  // Switch to another session: the chip goes into
  // sessionStates["chat-bg-fallback"].queued with the working set and the
  // active queue becomes empty — the old guard returned right here and the
  // fallback never ran.
  assert.strictEqual(await bridge.sessions.switchToSession("other-session"), true);

  disk.push({ role: "user", content: [{ type: "text", text: "后台兜底消息" }] });
  await harness.emit("chat:transcript_committed", { session_id: "chat-bg-fallback", transcript_revision: "rev-bg1" });
  await tick();
  await tick();

  // Switch back to the original session to observe (background working-set
  // snapshots are not in the getMany domain): the chip must have been drained
  // by the event-routed fallback and a user bubble must be present.
  assert.strictEqual(await bridge.sessions.switchToSession("chat-bg-fallback"), true);
  await tick();
  const view = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(view.queued.length, 0, "background legacy chip settles via event-sid-routed fallback");
  // The bubble was written into the background session's chatItems
  // (visible after switching back); switchToSession takes the cached fast
  // path and does not rebuild items, so the fallback-added item survives the
  // switch back.
  const bubble = view.chatItems.some(function (item) { return item.type === "user" && item.text === "后台兜底消息"; });
  const inMessages = view.messages.some(function (m) { return m && m.role === "user" && JSON.stringify(m.content).includes("后台兜底消息"); });
  assert.ok(bubble || inMessages,
    "background legacy chip turns into a user bubble (or is hydrated from the synced transcript) after switching away"
  );
}

async function terminalEventWinsStaleRunningOpen() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const firstLoad = deferred();
  let loads = 0;
  harness.handlers.load_session = function (args) {
    if (args.id !== "sched-terminal-wins") {
      return { metadata: { id: args.id, title: "Origin" }, messages: [], artifacts: [] };
    }
    loads += 1;
    if (loads === 1) return firstLoad.promise;
    return {
      metadata: { id: args.id, title: "Completed while opening" },
      messages: [], artifacts: [],
    };
  };
  const staleRun = {
    id: "run-terminal-wins",
    automationId: "automation-terminal-wins",
    sessionId: "sched-terminal-wins",
    status: "running",
    unread: false,
  };
  await bridge.sessions.switchToSession("chat-origin");
  const opening = bridge.scheduled.openScheduledRunChat(staleRun, {
    id: staleRun.automationId,
    name: "Terminal wins task",
  });
  await tick();
  harness.emit("chat:done", { session_id: staleRun.sessionId });
  firstLoad.resolve({
    metadata: { id: staleRun.sessionId, title: "Completed while opening" },
    messages: [], artifacts: [],
  });
  assert.strictEqual(await opening, true);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy, false, "terminal event should clear initial busy after hydration");

  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(staleRun, {
    id: staleRun.automationId,
    name: "Terminal wins task",
  }), true);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    false,
    "a stale running DTO must not move a terminal scheduled buffer back to active"
  );
  await bridge.chat.sendMessage("continue after terminal");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    1,
    "a follow-up after terminal should start normally instead of remaining queued"
  );

  const completedHarness = createBridgeHarness();
  const completedBridge = completedHarness.bridge;
  const completedSessionId = "owned-completed-session";
  await completedBridge.sessions.switchToSession("chat-origin");
  assert.strictEqual(await completedBridge.scheduled.openScheduledRunChat({
    id: "run-completed-owned",
    automationId: "automation-completed-owned",
    sessionId: completedSessionId,
    status: "completed",
    unread: true,
  }, { id: "automation-completed-owned", name: "Completed owned task" }), true);
  assert.strictEqual(await completedBridge.scheduled.exitScheduledRunChat(), true);
  assert.strictEqual(await completedBridge.scheduled.openScheduledRunChat({
    id: "run-completed-owned",
    automationId: "automation-completed-owned",
    sessionId: completedSessionId,
    status: "running",
    unread: false,
  }, { id: "automation-completed-owned", name: "Completed owned task" }), true);
  assert.strictEqual(
    completedBridge.state.get('chat').busy,
    false,
    "a completed durable open must remain terminal when an older running DTO arrives later"
  );
}

async function scheduledDoneBeforeBufferCreatesTerminalTombstone() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-origin");

  harness.emit("chat:done", { session_id: "sched-done-before-buffer" });
  await tick();
  await tick();
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-done-before-buffer",
    automationId: "automation-done-before-buffer",
    sessionId: "sched-done-before-buffer",
    status: "running",
    unread: false,
  }, { id: "automation-done-before-buffer", name: "Done first task" }), true);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    false,
    "a scheduled terminal event received before buffer creation must beat a later stale running DTO"
  );
  await bridge.chat.sendMessage("continue after done-first run");
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 0, "done-first terminal state must not strand follow-up input");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    1,
    "follow-up after a done-first run should start immediately"
  );

  harness.emit("chat:done", { session_id: "ordinary-done-without-buffer" });
  await tick();
  assert.ok(
    !Object.prototype.hasOwnProperty.call(bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy, "ordinary-done-without-buffer"),
    "an ordinary unknown chat:done must not create a background session buffer"
  );
}

async function authoritativeTurnSyncDoesNotCrossSessions() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-authority-a");
  harness.emit("chat:delta", { session_id: "chat-authority-a", text: "remote tail" });
  const authorityLoad = deferred();
  harness.handlers.load_session = function (args) {
    if (args.id === "chat-authority-a") return authorityLoad.promise;
    return { metadata: { id: args.id, title: "Other" }, messages: [], artifacts: [] };
  };
  harness.emit("chat:done", { session_id: "chat-authority-a" });
  await tick();
  const pendingSend = bridge.chat.sendMessage("must stay in A");
  await tick();
  assert.strictEqual(await bridge.sessions.switchToSession("chat-authority-b"), true);
  authorityLoad.resolve({
    metadata: { id: "chat-authority-a", title: "Authority A" },
    messages: [
      { role: "user", content: [{ type: "text", text: "remote prompt" }] },
      { role: "assistant", content: [{ type: "text", text: "remote tail" }] },
    ],
    artifacts: [],
    transcript_revision: "authority-a-final",
  });
  await pendingSend;
  await tick();
  assert.strictEqual(bridge.state.get('sessions').activeSessionId, "chat-authority-b");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "chat"; }).length,
    0,
    "a send awaiting Session A reconciliation must never drift into newly active Session B"
  );
}

async function authoritativeHydrateDropsReplayedAssistantTail() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-authority-tail");
  harness.emit("chat:delta", { session_id: "chat-authority-tail", text: "answer tail" });
  harness.handlers.load_session = function (args) {
    return {
      metadata: { id: args.id, title: "Authority tail" },
      messages: [
        { role: "user", content: [{ type: "text", text: "question" }] },
        { role: "assistant", content: [{ type: "text", text: "complete answer tail" }] },
      ],
      artifacts: [],
      transcript_revision: "authority-tail-final",
    };
  };
  harness.emit("chat:done", { session_id: "chat-authority-tail" });
  await tick();
  await tick();
  const assistantItems = bridge.state.get('chat').chatItems.filter(function (item) {
    return item.type === "assistant";
  });
  assert.strictEqual(assistantItems.length, 1, "durable full answer must replace the replayed assistant tail");
  assert.strictEqual(
    assistantItems[0].text,
    "complete answer tail",
    "the canonical assistant source must come from the authoritative full answer"
  );
  assert.strictEqual(
    assistantItems.some(function (item) { return item.interruptedDisplayOnly === true; }),
    false,
    "the mid-turn replay tail must not be appended after the authoritative full answer"
  );
}

async function interruptedTurnRetainsDisplayOnlyPartial() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "chat-interrupted-display-only";
  let durableMessages = [];
  harness.handlers.create_session = function () {
    return { id: sessionId, title: "New chat", transcript_revision: "empty" };
  };
  harness.handlers.list_sessions = function () {
    return [{ id: sessionId, title: "Interrupted display", message_count: durableMessages.length }];
  };
  harness.handlers.load_session = function () {
    return {
      metadata: {
        id: sessionId,
        title: "Interrupted display",
        message_count: durableMessages.length,
      },
      messages: JSON.parse(JSON.stringify(durableMessages)),
      artifacts: [],
      transcript_revision: "display-" + durableMessages.length,
    };
  };

  await bridge.sessions.createNewSession();
  await bridge.chat.sendMessage("first question");
  durableMessages = [
    { role: "user", content: [{ type: "text", text: "first question" }] },
  ];
  await harness.emit("chat:delta", { session_id: sessionId, text: "partial reply" });
  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Interrupted",
    error: null,
  });
  await tick();
  await tick();

  const interruptedState = bridge.state.get("chat");
  assert.strictEqual(
    interruptedState.messages.some(function (message) {
      return JSON.stringify(message).includes("partial reply");
    }),
    false,
    "an interrupted partial response must not enter the authoritative message list"
  );
  assert.ok(
    interruptedState.chatItems.some(function (item) {
      return item.type === "assistant" && item.interruptedDisplayOnly === true &&
        String(item.html || "").includes("partial reply");
    }),
    "the interrupted partial response must remain visible after authority reconciliation"
  );

  await bridge.chat.sendMessage("follow up");
  const followupState = bridge.state.get("chat");
  const firstUserIndex = followupState.chatItems.findIndex(function (item) {
    return item.type === "user" && item.text === "first question";
  });
  const partialIndex = followupState.chatItems.findIndex(function (item) {
    return item.type === "assistant" && item.interruptedDisplayOnly === true;
  });
  const followupIndex = followupState.chatItems.findIndex(function (item) {
    return item.type === "user" && item.text === "follow up";
  });
  assert.ok(
    firstUserIndex >= 0 && firstUserIndex < partialIndex && partialIndex < followupIndex,
    "the display-only partial must stay in its original turn when the user continues"
  );

  durableMessages = [
    { role: "user", content: [{ type: "text", text: "first question" }] },
    { role: "user", content: [{ type: "text", text: "follow up" }] },
    { role: "assistant", content: [{ type: "text", text: "complete follow-up" }] },
  ];
  await harness.emit("chat:delta", { session_id: sessionId, text: "complete follow-up" });
  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Completed",
    error: null,
  });
  await tick();
  await tick();

  const completedState = bridge.state.get("chat");
  const completedPartialIndex = completedState.chatItems.findIndex(function (item) {
    return item.type === "assistant" && item.interruptedDisplayOnly === true &&
      String(item.html || "").includes("partial reply");
  });
  const completedFollowupIndex = completedState.chatItems.findIndex(function (item) {
    return item.type === "user" && item.text === "follow up";
  });
  assert.ok(
    completedPartialIndex >= 0 && completedPartialIndex < completedFollowupIndex,
    "later authoritative refreshes must not move the interrupted partial into another turn"
  );
  assert.strictEqual(
    completedState.messages.some(function (message) {
      return JSON.stringify(message).includes("partial reply");
    }),
    false,
    "later turns must not promote the display-only partial into model context"
  );
}

async function remoteInterruptedTurnKeepsItsDisplayPosition() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "chat-remote-interrupted-display";
  let durableMessages = [
    { role: "user", content: [{ type: "text", text: "older question" }] },
    { role: "assistant", content: [{ type: "text", text: "remote partial reply" }] },
  ];
  harness.handlers.load_session = function () {
    return {
      metadata: {
        id: sessionId,
        title: "Remote interrupted display",
        message_count: durableMessages.length,
      },
      messages: JSON.parse(JSON.stringify(durableMessages)),
      artifacts: [],
      transcript_revision: "remote-" + durableMessages.length,
    };
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", {
    session_id: sessionId,
    content: "remote question",
    operation: "append",
    base_transcript_revision: "remote-2",
  });
  await harness.emit("chat:turn_started", { session_id: sessionId });
  durableMessages = [...durableMessages,
    { role: "user", content: [{ type: "text", text: "remote question" }] },
  ];
  await harness.emit("chat:delta", {
    session_id: sessionId,
    text: "remote partial reply",
  });
  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Interrupted",
    error: null,
  });
  await tick();
  await tick();

  const chatItems = bridge.state.get("chat").chatItems;
  const olderUserIndex = chatItems.findIndex(function (item) {
    return item.type === "user" && item.text === "older question";
  });
  const remoteUserIndex = chatItems.findIndex(function (item) {
    return item.type === "user" && item.text === "remote question";
  });
  const partialIndex = chatItems.findIndex(function (item) {
    return item.type === "assistant" && item.interruptedDisplayOnly === true &&
      String(item.html || "").includes("remote partial reply");
  });
  assert.ok(
    olderUserIndex >= 0 && olderUserIndex < remoteUserIndex && remoteUserIndex < partialIndex,
    "a remote interrupted partial must stay after the remote user turn, not an older turn"
  );
}

async function interruptedTurnWithoutUserItemDropsPartial() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "chat-interrupted-no-user-anchor";
  let durableMessages = [
    { role: "assistant", content: [{ type: "text", text: "old reply" }] },
  ];
  harness.handlers.list_sessions = function () {
    return [{ id: sessionId, title: "Unanchored interrupt", message_count: durableMessages.length }];
  };
  harness.handlers.load_session = function () {
    return {
      metadata: {
        id: sessionId,
        title: "Unanchored interrupt",
        message_count: durableMessages.length,
      },
      messages: JSON.parse(JSON.stringify(durableMessages)),
      artifacts: [],
      transcript_revision: "no-user-" + durableMessages.length,
    };
  };

  // transcript 里没有任何 user 消息(无 user 气泡、无法锚定轮次)的中断:
  // 不得把全部历史 assistant 项标记为仅展示,否则权威重载会在末尾复活它们,
  // 复制出整段历史的重复副本。
  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:turn_started", { session_id: sessionId });
  await harness.emit("chat:delta", { session_id: sessionId, text: "orphan partial" });
  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Interrupted",
    error: null,
  });
  await tick();
  await tick();

  const unanchoredState = bridge.state.get("chat");
  assert.ok(
    !unanchoredState.chatItems.some(function (item) {
      return item.interruptedDisplayOnly === true;
    }),
    "without any user turn anchor, nothing may be marked display-only"
  );
  assert.strictEqual(
    unanchoredState.chatItems.filter(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("old reply");
    }).length,
    1,
    "authority reconciliation must not duplicate the unanchored history"
  );
  assert.ok(
    !unanchoredState.chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("orphan partial");
    }),
    "an unanchorable interrupted partial must not be resurrected by authority reconciliation"
  );

  durableMessages = [
    { role: "assistant", content: [{ type: "text", text: "old reply" }] },
    { role: "user", content: [{ type: "text", text: "next question" }] },
    { role: "assistant", content: [{ type: "text", text: "clean reply" }] },
  ];
  await bridge.chat.sendMessage("next question");
  await harness.emit("chat:delta", { session_id: sessionId, text: "clean reply" });
  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Completed",
    error: null,
  });
  await tick();
  await tick();

  const followupState = bridge.state.get("chat");
  const assistantMessages = followupState.messages.filter(function (message) {
    return message.role === "assistant";
  });
  assert.ok(
    assistantMessages.length > 0 &&
      !JSON.stringify(assistantMessages).includes("orphan partial"),
    "the dropped partial must not leak into the next authoritative assistant message"
  );
}

async function completedTurnWaitsForAssistantInAuthoritySnapshot() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "chat-created-authority-barrier";
  let authorityLoads = 0;
  let remoteTurnStarted = false;
  harness.handlers.load_session = function () {
    if (!remoteTurnStarted) {
      return {
        metadata: { id: sessionId, title: "New chat", message_count: 0 },
        messages: [], artifacts: [], transcript_revision: "empty",
      };
    }
    authorityLoads += 1;
    if (authorityLoads === 1) {
      return {
        metadata: { id: sessionId, title: "Question", message_count: 1 },
        messages: [{ role: "user", content: [{ type: "text", text: "question" }] }],
        artifacts: [],
        transcript_revision: "user-only-stale",
      };
    }
    return {
      metadata: { id: sessionId, title: "Question", message_count: 2 },
      messages: [
        { role: "user", content: [{ type: "text", text: "question" }] },
        { role: "assistant", content: [{ type: "text", text: "final answer" }] },
      ],
      artifacts: [],
      transcript_revision: "turn-final",
    };
  };

  await bridge.sessions.switchToSession(sessionId);
  remoteTurnStarted = true;
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  harness.emit("chat:delta", { session_id: sessionId, text: "final answer" });
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "turn-final",
  });
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();

  assert.ok(
    bridge.state.get('chat').chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("final answer");
    }),
    "a stale user-only snapshot must not erase the completed streaming assistant bubble"
  );
  await new Promise(function (resolve) { setTimeout(resolve, 300); });
  await tick();
  assert.ok(authorityLoads >= 2, "authority reconciliation should retry until the assistant is durable");
  assert.ok(
    bridge.state.get('chat').chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("final answer");
    }),
    "the durable assistant snapshot must converge without a visible reply disappearing"
  );
}

async function localCompletedTurnNeverBlocksTheNextMessage() {
  for (const bridgeKind of ["tauri", "web"]) {
    const harness = createBridgeHarness(null, {
      bridgeKind,
      setTimeout: function (callback) { return setImmediate(callback); },
    });
    const bridge = harness.bridge;
    const sessionId = "chat-local-terminal-nonblocking-" + bridgeKind;
    const durable = {
      metadata: { id: sessionId, title: "Local nonblocking", message_count: 0 },
      messages: [],
      artifacts: [],
      transcript_revision: "revision-before-local-turn",
    };
    harness.handlers.load_session = function () {
      return JSON.parse(JSON.stringify(durable));
    };

    await bridge.sessions.switchToSession(sessionId);
    await bridge.chat.sendMessage("first local question");
    await harness.emit("chat:delta", {
      session_id: sessionId,
      text: "first local answer",
    });

    // Even if a readback would still expose an older revision, chat:done for a
    // locally owned turn must release the input immediately. Rust emits the
    // committed marker only after persisting the terminal transcript; the UI
    // must not reclassify that local completion as a remote synchronization gate.
    await harness.emit("chat:transcript_committed", {
      session_id: sessionId,
      transcript_revision: "revision-after-local-turn",
    });
    await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
    for (let settleTick = 0; settleTick < 12; settleTick++) await tick();

    const afterDone = bridge.state.get("chat");
    assert.strictEqual(afterDone.busy, false,
      bridgeKind + " completed local turn must release busy immediately");
    assert.ok(
      !afterDone.chatItems.some(function (item) { return item && item.authoritySyncNotice; }),
      bridgeKind + " completed local turn must not surface an authority-sync warning"
    );

    await bridge.chat.sendMessage("second local question");
    const chatCommand = bridgeKind === "web" ? "web_access_chat" : "chat";
    assert.strictEqual(
      harness.calls.filter(function (call) { return call.cmd === chatCommand; }).length,
      2,
      bridgeKind + " stale readback must not prevent the next local message from reaching the engine"
    );
  }

  [tauriBridge, webBridge].forEach(function (source) {
    assert.ok(source.includes("completedLocalTurn"),
      "desktop and Web bridges must distinguish local completion from remote reconciliation");
    assert.ok(source.includes("authoritySyncNotice"),
      "desktop and Web bridges must deduplicate authority-sync notices");
  });
}

async function completedTurnUsesCommittedRevisionAsAuthority() {
  const harness = createBridgeHarness(null, {
    // A broken implementation exhausts all fallback retries. Keep that path
    // deterministic and fast instead of adding more than a second to the test.
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-committed-revision-authority";
  let durable = {
    metadata: { id: sessionId, title: "Revision authority", message_count: 0 },
    messages: [],
    artifacts: [],
    transcript_revision: "revision-before-turn",
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", {
    session_id: sessionId,
    text: "stream presentation",
  });

  // Native/provider tools may normalize the terminal assistant block before
  // persistence. The committed revision, rather than byte-identical streamed
  // presentation, proves which durable snapshot belongs to this turn.
  durable = {
    metadata: { id: sessionId, title: "Revision authority", message_count: 2 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "canonical persisted answer" }] },
    ],
    artifacts: [],
    transcript_revision: "revision-after-turn",
  };
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-after-turn",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  await tick();
  await tick();

  const state = bridge.state.get("chat");
  assert.ok(
    state.chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("canonical persisted answer");
    }),
    "the committed revision must allow canonical hydration when streamed presentation differs"
  );
  assert.ok(
    !state.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("权威记录暂未同步");
    }),
    "a matching committed revision must not produce a false unsynced warning"
  );

  [tauriBridge, webBridge].forEach(function (source) {
    assert.ok(source.includes('remoteCommittedRevision = revision'),
      "desktop and Web bridges must both retain the committed turn revision");
    assert.ok(source.includes('savedRevision !== expectedCommittedRevision'),
      "desktop and Web bridges must both reconcile by committed revision");
  });
}

async function completedTurnKeepsWarningWhenRevisionMismatches() {
  const harness = createBridgeHarness(null, {
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-revision-mismatch-warning";
  let durable = {
    metadata: { id: sessionId, title: "Revision mismatch", message_count: 0 },
    messages: [],
    artifacts: [],
    transcript_revision: "revision-stale",
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "stream presentation" });

  // 后端提交的 revision 与快照携带的 revision 不一致:持久化快照不属于本轮,
  // 必须保留同步警告,不得假装收敛。
  durable = {
    metadata: { id: sessionId, title: "Revision mismatch", message_count: 2 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "canonical persisted answer" }] },
    ],
    artifacts: [],
    transcript_revision: "revision-different-turn",
  };
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-committed-this-turn",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  // 负向路径会耗尽 6 次重试:用 setImmediate 加速的轮次等待对账终态。
  for (let mismatchTick = 0; mismatchTick < 20; mismatchTick++) await tick();

  const state = bridge.state.get("chat");
  assert.ok(
    state.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("权威记录暂未同步");
    }),
    "a mismatched committed revision must keep the unsynced warning"
  );
}

async function completedTurnAdoptsLateCommittedRevision() {
  const harness = createBridgeHarness(null, {
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-late-committed-revision";
  let durable = {
    metadata: { id: sessionId, title: "Late committed", message_count: 0 },
    messages: [],
    artifacts: [],
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "stream presentation" });

  // Relay replay 可能在 chat:done 之后才送达 commit marker:对账重试窗口内
  // 应拾取迟到的 revision 并收敛,而不是停留在较弱的展示身份回退上。
  durable = {
    metadata: { id: sessionId, title: "Late committed", message_count: 2 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "canonical persisted answer" }] },
    ],
    artifacts: [],
    transcript_revision: "revision-after-done",
  };
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  await tick();
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-after-done",
  });
  for (let i = 0; i < 8; i++) await tick();

  const state = bridge.state.get("chat");
  assert.ok(
    state.chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("canonical persisted answer");
    }),
    "a commit marker delivered after done must be adopted during retry"
  );
  assert.ok(
    !state.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("权威记录暂未同步");
    }),
    "adopting the late committed revision must not warn"
  );
}

async function completedTurnFallsBackWhenSnapshotLacksRevision() {
  const harness = createBridgeHarness(null, {
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-snapshot-no-revision";
  let durable = {
    metadata: { id: sessionId, title: "No revision", message_count: 0 },
    messages: [],
    artifacts: [],
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "final answer" });

  // 旧契约/旧后端快照不含 transcript_revision 字段:即使已收到 committed 事件,
  // 也不能因「期望非空但快照无字段」而必然失败,应回退到消息身份校验。
  durable = {
    metadata: { id: sessionId, title: "No revision", message_count: 2 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "final answer" }] },
    ],
    artifacts: [],
  };
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-committed-this-turn",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  await tick();
  await tick();

  const state = bridge.state.get("chat");
  assert.ok(
    state.chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("final answer");
    }),
    "a snapshot without a revision field must fall back to identity reconciliation"
  );
  assert.ok(
    !state.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("权威记录暂未同步");
    }),
    "the fallback path must not produce a false unsynced warning"
  );
}

async function completedTurnAdoptsRevisionBumpDuringRetry() {
  const harness = createBridgeHarness(null, {
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-revision-bump-during-retry";
  let durable = {
    metadata: { id: sessionId, title: "Revision bump", message_count: 0 },
    messages: [],
    artifacts: [],
    transcript_revision: "revision-before-turn",
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "stream presentation" });

  // 回合 1 提交 revision-after-turn 并完成;但此刻持久化快照仍停在
  // revision-before-turn(模拟落盘延迟),reconcile 第一次尝试必然失败。
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-after-turn",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  await tick();

  // 在回合 1 的 reconcile 重试窗口内,回合 2 已提交并落盘:快照推进到
  // revision-2,committed 事件也到达。每 attempt 重读 live revision 的修复
  // 应收敛;若只在期望为空时重读(旧实现),6 次重试会一直拿 revision-after-turn
  // 比较 revision-2 → 全部失败 → 误报「权威记录暂未同步」。
  durable = {
    metadata: { id: sessionId, title: "Revision bump", message_count: 4 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "canonical answer 1" }] },
      { role: "user", content: [{ type: "text", text: "followup" }] },
      { role: "assistant", content: [{ type: "text", text: "canonical answer 2" }] },
    ],
    artifacts: [],
    transcript_revision: "revision-2",
  };
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-2",
  });
  for (let bumpTick = 0; bumpTick < 12; bumpTick++) await tick();

  const state = bridge.state.get("chat");
  assert.ok(
    state.chatItems.some(function (item) {
      return item.type === "assistant" && String(item.html || "").includes("canonical answer 2");
    }),
    "a revision bump during the retry window must be adopted by the running reconcile"
  );
  assert.ok(
    !state.chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("权威记录暂未同步");
    }),
    "a revision bump during retry must not produce a false unsynced warning"
  );
}

async function editLastTurnBlockedWhileAuthorityReconcilePending() {
  const harness = createBridgeHarness(null, {
    setTimeout: function (callback) { return setImmediate(callback); },
  });
  const bridge = harness.bridge;
  const sessionId = "chat-edit-blocked-unsynced";
  let durable = {
    metadata: { id: sessionId, title: "Edit blocked", message_count: 0 },
    messages: [],
    artifacts: [],
    transcript_revision: "revision-before-turn",
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  await bridge.sessions.switchToSession(sessionId);
  await harness.emit("chat:user_message", { session_id: sessionId, content: "question" });
  await harness.emit("chat:delta", { session_id: sessionId, text: "stream answer" });

  // 快照 revision 与 committed 不匹配:权威对账必然失败,remoteTurnActive
  // 保持 true。此时编辑应被拦截(remoteTurnSyncing),而不是清掉 revision
  // 继续编辑——否则陈旧 committed 事件会在编辑中重武装旧 revision。
  durable = {
    metadata: { id: sessionId, title: "Edit blocked", message_count: 2 },
    messages: [
      { role: "user", content: [{ type: "text", text: "question" }] },
      { role: "assistant", content: [{ type: "text", text: "persisted answer" }] },
    ],
    artifacts: [],
    transcript_revision: "revision-stale",
  };
  await harness.emit("chat:transcript_committed", {
    session_id: sessionId,
    transcript_revision: "revision-committed-this-turn",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  // 负向路径耗尽 6 次重试:setImmediate 加速的轮次等待对账终态。
  for (let mismatchTick = 0; mismatchTick < 20; mismatchTick++) await tick();

  const editCallsBefore = harness.calls.filter(function (call) { return call.cmd === "edit_last_turn"; }).length;
  await bridge.interaction.editLastTurn("edited question");
  await bridge.interaction.editLastTurn("edited question again");
  const editCallsAfter = harness.calls.filter(function (call) { return call.cmd === "edit_last_turn"; }).length;
  assert.strictEqual(
    editCallsAfter, editCallsBefore,
    "editing must be blocked while the authority reconcile is still pending"
  );

  const blockedState = bridge.state.get("chat");
  assert.strictEqual(
    blockedState.chatItems.filter(function (item) {
      return item && item.authoritySyncNotice;
    }).length,
    1,
    "repeated blocked actions must keep a single sync-pending notice"
  );
}

// Tool results also use role="user" in state.messages. Editing the last turn
// must cut at the genuine prompt and remove its complete tool round-trip.
async function editLastTurnCutsAtRealUserMessageBeforeToolResult(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-edit-tool-result-" + bridgeKind;
  harness.handlers.load_session = function () {
    return {
      metadata: { id: sessionId, title: "Edit with tool result", message_count: 4 },
      messages: [
        { role: "user", content: [{ type: "text", text: "original question" }] },
        { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "Bash", input: {} }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: "tool output" }] },
        { role: "assistant", content: [{ type: "text", text: "final answer" }] },
      ],
      artifacts: [],
    };
  };

  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);
  const before = bridge.state.get("chat").messages;
  assert.strictEqual(before.length, 4, "seeded transcript must include the tool round-trip");

  await bridge.interaction.editLastTurn("edited question");
  const after = bridge.state.get("chat").messages;
  assert.deepStrictEqual(
    after,
    [{ role: "user", content: [{ type: "text", text: "edited question" }] }],
    "edit must cut the whole last turn including the trailing tool_result"
  );
  const editCalls = harness.calls.filter(function (call) { return call.cmd === "edit_last_turn"; });
  assert.strictEqual(editCalls.length, 1, "edit_last_turn must be invoked exactly once");
}

async function rejectedEditRestoresAuthoritativeTranscript(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-edit-rejected-" + bridgeKind;
  const durable = {
    metadata: { id: sessionId, title: "Rejected edit", message_count: 3 },
    messages: [
      { role: "user", content: [{ type: "text", text: "older editable prompt" }] },
      { role: "assistant", content: [{ type: "text", text: "older response" }] },
      { role: "user", content: [{ type: "image_url", image_url: { url: "data:image/png;base64,AAAA" } }] },
    ],
    artifacts: [],
    transcript_revision: "revision-before-rejected-edit",
  };
  harness.handlers.load_session = function () {
    return JSON.parse(JSON.stringify(durable));
  };

  assert.strictEqual(await bridge.sessions.switchToSession(sessionId), true);
  await bridge.interaction.editLastTurn("must not replace the older prompt");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(bridge.state.get("chat").messages)),
    [{ role: "user", content: [{ type: "text", text: "must not replace the older prompt" }] }],
    "the edit remains optimistic until the engine publishes its terminal decision"
  );

  await harness.emit("chat:done", {
    session_id: sessionId,
    status: "Failed",
    error: "Cannot edit the latest user content",
    operation_rejected: true,
  });
  for (let reconcileTick = 0; reconcileTick < 12; reconcileTick++) await tick();

  const state = bridge.state.get("chat");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(state.messages)),
    durable.messages,
    "a rejected edit must hydrate the unchanged durable transcript"
  );
  assert.strictEqual(state.busy, false, "a rejected edit must release the busy state");
}

async function desktopSendChecksTheDisplayedMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-mode-mismatch';
  let backendMode = 'yolo';
  let failRead = false;
  let nextModeRead;
  const submissions = [];
  handlers.get_mode_state = () => {
    if (failRead) throw new Error('fixture mode read failed');
    if (nextModeRead) {
      const response = nextModeRead;
      nextModeRead = null;
      return response;
    }
    return { mode: backendMode };
  };
  handlers.chat = (args) => {
    submissions.push(args);
    if (args.expectedMode !== backendMode) throw new Error('session_mode_changed');
    // A legacy native reply may confirm admission without a turn generation.
    if (args.message === 'confirmed mode') return;
    return String(submissions.length);
  };
  await bridge.sessions.switchToSession(sid);
  assert.equal(bridge.state.get('chat').modeState.mode, 'yolo');
  backendMode = 'plan';
  await assert.rejects(bridge.chat.sendMessage('mode mismatch'), /session_mode_changed/);
  assert.equal(submissions[0].expectedMode, 'yolo');
  assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
  assert.equal(bridge.state.get('chat').messages.length, 0);

  // A delayed composer or attachment preflight must keep the clicked mode
  // even if the display and native state agree on a newer value by dispatch.
  await assert.rejects(bridge.chat.sendMessage('prepared under YOLO', {}, null, 'yolo'), /session_mode_changed/);
  assert.equal(submissions[1].expectedMode, 'yolo');

  let completeOldRead;
  nextModeRead = new Promise((resolve) => { completeOldRead = resolve; });
  const oldRefresh = bridge.interaction.syncModeState();
  await bridge.interaction.syncModeState();
  completeOldRead({ mode: 'yolo' });
  await oldRefresh;
  assert.equal(bridge.state.get('chat').modeState.mode, 'plan');

  let publishedMode;
  const unsubscribe = bridge.state.subscribe('chat', (snapshot) => { publishedMode = snapshot.modeState.mode; });
  failRead = true;
  await bridge.interaction.syncModeState();
  assert.equal(publishedMode, null);
  await assert.rejects(bridge.chat.sendMessage('unconfirmed mode'), /session_mode_changed/);
  assert.equal(submissions.length, 2);
  assert.equal(bridge.state.get('chat').messages.length, 0);

  failRead = false;
  await bridge.interaction.syncModeState();
  assert.equal(publishedMode, 'plan');
  nextModeRead = {};
  await bridge.interaction.syncModeState();
  assert.strictEqual(publishedMode, null, 'a successful read without mode must clear the published Plan');
  await assert.rejects(bridge.chat.sendMessage('no confirmed mode'), /session_mode_changed/);
  nextModeRead = { mode: 'unrecognized-mode' };
  await bridge.interaction.syncModeState();
  await assert.rejects(bridge.chat.sendMessage('unknown mode value'), /session_mode_changed/);

  await bridge.interaction.syncModeState();
  assert.equal(publishedMode, 'plan');
  handlers.set_plan_mode_next = () => ({});
  await bridge.interaction.setPlanModeNext();
  assert.strictEqual(publishedMode, null, 'a mode-setting acknowledgement without mode must leave it unconfirmed');
  await assert.rejects(bridge.chat.sendMessage('unconfirmed mode acknowledgement'), /session_mode_changed/);
  assert.equal(submissions.length, 2, 'ambiguous authoritative replies must never call native chat');

  await bridge.interaction.syncModeState();
  assert.equal(publishedMode, 'plan');
  await bridge.chat.sendMessage('confirmed mode', {}, null, 'plan');
  assert.equal(submissions.length, 3);
  assert.equal(submissions[2].expectedMode, 'plan');

  let steered = 0;
  handlers.steer_chat = () => {
    steered++;
    return 'steer-1';
  };
  assert.equal(await bridge.chat.sendMessage('follow up in the running Plan turn', {}, null, 'plan'), 'restored');
  assert.equal(steered, 0, 'host-only turn identity cannot authorize native steering');
  assert.equal(bridge.state.get('chat').queued.length, 0, 'uncertain follow-ups must wait for explicit resend');
  const [followUp] = bridge.state.get('chat').unsentDrafts;
  assert.equal(followUp.text, 'follow up in the running Plan turn');
  assert.equal(submissions.length, 3);
  backendMode = 'yolo';
  await bridge.interaction.syncModeState();
  const planTarget = bridge.chat.captureSteerTarget(sid);
  assert.equal(planTarget.mode, 'plan');
  assert.equal(await bridge.chat.sendMessage('next YOLO turn', { followUpSessionId: sid }, null, 'yolo', { steerTarget: planTarget }), true);
  assert.equal(steered, 0, 'do not steer a running Plan turn under a YOLO composer');
  assert.equal(bridge.state.get('chat').queued[0].text, 'next YOLO turn');
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.equal(submissions[3].expectedMode, 'yolo');
  assert.equal(submissions.length, 4, 'turn completion must not resend the held follow-up');
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  assert.equal(await bridge.chat.sendMessage('follow-up delayed by preparation', { followUpSessionId: sid }, null, 'yolo'), 'restored');
  assert.equal(submissions.length, 4, 'completion during preparation cannot turn a follow-up into a new send');
  const destination = { sessionId: sid, draftEpoch: bridge.state.get('sessions').draftEpoch, maxLength: 100000 };
  assert.equal(bridge.chat.takeUnsentDraft(followUp.id, destination), true);
  assert.equal(await bridge.chat.sendMessage(bridge.chat.getComposerDraft(), {}, null, 'yolo'), true);
  assert.equal(submissions[4].message, 'follow up in the running Plan turn');
  unsubscribe();
}

async function desktopSteerBindsTheCapturedNativeTurn() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-bound-steer-generation';
  let generation = '17';
  const steers = [];
  const sends = [];
  handlers.get_mode_state = () => ({ mode: 'auto', ask_on_guardrail: true });
  handlers.chat = ({ expectedMode, message }) => {
    assert.equal(expectedMode, 'auto');
    sends.push(message);
    return generation;
  };
  handlers.steer_chat = (args) => {
    steers.push(args);
    return 'steer-1';
  };
  await bridge.sessions.switchToSession(sid);
  assert.equal(await bridge.chat.sendMessage('first', {}, null, 'auto'), true);
  const target = bridge.chat.captureSteerTarget(sid);
  assert.equal(target.sessionId, sid);
  assert.equal(target.generation, '17');
  assert.equal(await bridge.chat.sendMessage('matching follow-up', { followUpSessionId: sid }, null, 'auto', {
    steerTarget: target,
  }), true);
  await tick();
  assert.equal(steers.length, 1);
  assert.deepEqual(
    new Set(Object.keys(steers[0])),
    new Set(['content', 'expectedTurnGeneration', 'sessionId']),
    'checked steer sends precisely the native command payload',
  );
  assert.equal(steers[0].sessionId, sid);
  assert.equal(steers[0].content, 'matching follow-up');
  assert.equal(steers[0].expectedTurnGeneration, '17');
  await harness.emit('chat:steer_committed', { session_id: sid, steer_id: 'steer-1' });
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  generation = '18';
  assert.equal(await bridge.chat.sendMessage('second', {}, null, 'auto'), true);
  assert.equal(await bridge.chat.sendMessage('old follow-up', { followUpSessionId: sid }, null, 'auto', {
    steerTarget: target,
  }), 'restored');
  assert.equal(steers.length, 1, 'the previous turn cannot be retargeted to the new generation');
  assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'old follow-up'));
  const secondTarget = bridge.chat.captureSteerTarget(sid);
  const delayedFollowUp = bridge.chat.sendMessage('late during attachment preparation', { followUpSessionId: sid }, null, 'auto', {
    steerTarget: secondTarget,
  });
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  assert.equal(await delayedFollowUp, 'restored');
  assert.deepEqual(sends, ['first', 'second']);
  assert.equal(steers.length, 1);
  assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'late during attachment preparation'));

  generation = '19';
  assert.equal(await bridge.chat.sendMessage('third', {}, null, 'auto'), true);
  const rejected = deferred();
  handlers.steer_chat = () => rejected.promise;
  assert.equal(await bridge.chat.sendMessage('checked steer refused', { followUpSessionId: sid }, null, 'auto', {
    steerTarget: bridge.chat.captureSteerTarget(sid),
  }), true);
  bridge.chat.setComposerDraft('new independent draft');
  rejected.reject(new Error('steer_chat_not_enqueued: original turn changed'));
  await tick();
  assert.equal(bridge.chat.getComposerDraft(), 'new independent draft');
  assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'checked steer refused'));
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.deepEqual(sends, ['first', 'second', 'third']);
}

async function desktopCheckedSteerRecoveryDoesNotResend() {
  for (const outcome of ['retired', 'dropped', 'timeout', 'timeout-empty', 'timeout-late-commit', 'timeout-late-drop',
    'timeout-late-before-done', 'timeout-late-refused', 'timeout-late-no-engine', 'timeout-late-channel-full',
    'timeout-late-uncertain', 'withdraw-unconfirmed', 'committed']) {
    const timers = [];
    const harness = createBridgeHarness(null, {
      setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
      clearTimeout() {},
    });
    const { bridge, handlers } = harness;
    const sid = `checked-steer-${outcome}`;
    let mode = 'auto';
    const sends = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = args => {
      assert.equal(args.expectedMode, mode);
      sends.push(args.message);
      return String(sends.length);
    };
    const transportTimeout = outcome.startsWith('timeout');
    const lateAccept = deferred();
    handlers.steer_chat = () => transportTimeout ? lateAccept.promise : 'steer-checked';
    handlers.withdraw_steer = () => outcome === 'withdraw-unconfirmed' ? 'not_pending' : 'retired';
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('running turn', {}, null, 'auto');
    const target = bridge.chat.captureSteerTarget(sid);
    assert.equal(await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target }), true);
    await tick();
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    assert.equal(await bridge.chat.sendMessage('ordinary next turn', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target }), true);
    const composer = outcome === 'timeout-empty' ? '' : 'occupied composer';
    bridge.chat.setComposerDraft(composer);
    if (outcome === 'timeout-late-before-done') {
      timers.find(entry => entry.ms === 25000).fn();
      await tick();
      lateAccept.resolve('steer-checked');
      await tick();
      assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
      assert.equal(bridge.state.get('chat').queued[0]?.steerId, 'steer-checked');
    }
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    if (outcome !== 'timeout-late-before-done') assert.deepEqual(sends, ['running turn']);
    if (outcome === 'timeout-late-before-done') {
      assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
    } else if (outcome === 'retired' || outcome === 'withdraw-unconfirmed' || transportTimeout) {
      const timer = timers.find(entry => entry.ms === (transportTimeout ? 25000 : 60000));
      assert.ok(timer, outcome);
      timer.fn();
    } else {
      await harness.emit(`chat:steer_${outcome}`, { session_id: sid, steer_id: 'steer-checked' });
    }
    await tick();
    await tick();
    assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
    const held = transportTimeout || outcome === 'withdraw-unconfirmed';
    if (held) {
      const queue = bridge.state.get('chat').queued;
      assert.equal(queue.length, 1, outcome);
      assert.equal(queue[0].text, 'checked follow-up', outcome);
      assert.equal(queue[0].unconfirmed, true, outcome);
      assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), false);
      if (outcome === 'timeout-late-commit' || outcome === 'timeout-late-drop') {
        lateAccept.resolve('steer-checked');
        await tick();
        assert.equal(bridge.state.get('chat').queued[0]?.steerId, 'steer-checked');
        assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
        await harness.emit(`chat:steer_${outcome === 'timeout-late-commit' ? 'committed' : 'dropped'}`, {
          session_id: sid, steer_id: 'steer-checked',
        });
        await tick();
        assert.equal(bridge.state.get('chat').queued.length, 0);
        assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), outcome === 'timeout-late-drop');
        assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
      } else if (['timeout-late-refused', 'timeout-late-no-engine', 'timeout-late-channel-full', 'timeout-late-uncertain'].includes(outcome)) {
        const refusalReasons = {
          'timeout-late-refused': 'steer target changed',
          'timeout-late-no-engine': 'no live engine',
          'timeout-late-channel-full': 'channel full',
        };
        const refused = Object.hasOwn(refusalReasons, outcome);
        lateAccept.reject(new Error(refused ? `steer_chat_not_enqueued: ${refusalReasons[outcome]}` : 'transport disconnected'));
        await tick();
        assert.equal(bridge.state.get('chat').queued.length, refused ? 0 : 1);
        assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), refused);
        assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
      }
      assert.equal(bridge.chat.getComposerDraft(), composer);
      continue;
    }
    const retained = (bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up');
    assert.equal(retained, outcome !== 'committed', outcome);
    assert.equal(bridge.state.get('chat').queued.length, 0);
    assert.equal(bridge.chat.getComposerDraft(), composer);
  }
}

async function desktopCheckedDropKeepsChipWhenRecoveryIsFull() {
  const harness = createBridgeHarness(null, {
    setTimeout() { return 1; },
    clearTimeout() {},
  });
  const { bridge, handlers } = harness;
  const sid = 'checked-steer-full-recovery';
  const sends = [];
  handlers.get_mode_state = () => ({ mode: 'auto' });
  handlers.chat = args => {
    sends.push(args.message);
    return '17';
  };
  handlers.steer_chat = () => 'steer-full-recovery';
  await bridge.sessions.switchToSession(sid);
  assert.equal(await bridge.chat.sendMessage('running turn', {}, null, 'auto'), true);
  assert.equal(await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', {
    steerTarget: bridge.chat.captureSteerTarget(sid),
  }), true);
  await tick();
  bridge.chat.setComposerDraft('occupied composer');
  for (let index = 0; index < 256; index++) {
    assert.equal(bridge.chat.retainUnsentDraft('old recovery ' + index), true);
  }
  await harness.emit('chat:steer_dropped', { session_id: sid, steer_id: 'steer-full-recovery' });
  await tick();
  const { queued, unsentDrafts } = bridge.state.get('chat');
  assert.equal(queued.length, 1);
  assert.equal(queued[0].text, 'checked follow-up');
  assert.equal(queued[0].unconfirmed, true);
  assert.equal(unsentDrafts.length, 256);
  assert.equal(unsentDrafts[0].text, 'old recovery 0');
  assert.equal(unsentDrafts.at(-1).text, 'old recovery 255');
  assert.equal(bridge.chat.getComposerDraft(), 'occupied composer');
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.deepEqual(sends, ['running turn']);
  assert.equal(bridge.state.get('chat').queued[0].text, 'checked follow-up');
}

async function desktopQueueRefusalPreservesOrderAfterHeldChipSettles() {
  const timers = [];
  const { bridge, handlers, emit } = createBridgeHarness(null, {
    setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
    clearTimeout() {},
  });
  const sid = 'checked-held-prior-settlement';
  let mode = 'auto';
  const heldSteer = deferred();
  const firstQueued = deferred();
  const sends = [];
  handlers.get_mode_state = () => ({ mode });
  handlers.chat = args => {
    sends.push(args.message);
    return args.message === 'first ordinary' ? firstQueued.promise : String(sends.length);
  };
  handlers.steer_chat = () => heldSteer.promise;
  handlers.withdraw_steer = () => 'retired';
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('running turn', {}, null, 'auto');
  const target = bridge.chat.captureSteerTarget(sid);
  await bridge.chat.sendMessage('held follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target });
  await tick();
  timers.find(entry => entry.ms === 25000).fn();
  await tick();
  mode = 'plan';
  await bridge.interaction.syncModeState();
  for (const text of ['first ordinary', 'second ordinary']) {
    await bridge.chat.sendMessage(text, { followUpSessionId: sid }, null, 'plan', { steerTarget: target });
  }
  mode = 'auto';
  await emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.deepEqual(sends, ['running turn', 'first ordinary']);
  heldSteer.resolve('steer-held-preceding');
  await tick();
  await emit('chat:steer_dropped', { session_id: sid, steer_id: 'steer-held-preceding' });
  await tick();
  firstQueued.reject(new Error('session_mode_changed'));
  await tick();
  await tick();
  const queue = bridge.state.get('chat').queued;
  assert.deepEqual(Array.from(queue, item => item.text), ['first ordinary', 'second ordinary']);
  assert.equal(queue[0].modeChanged, true);
  assert.deepEqual(sends, ['running turn', 'first ordinary']);
}

async function desktopCheckedWatchdogUsesLiveQueue() {
  for (const cancelChecked of [true, false]) {
    const timers = [];
    const harness = createBridgeHarness(null, {
      setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
      clearTimeout() {},
    });
    const { bridge, handlers } = harness;
    const sid = `checked-watchdog-${cancelChecked}`;
    let mode = 'auto';
    const sends = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = args => { sends.push(args.message); return String(sends.length); };
    const withdrawal = deferred();
    let withdrawCount = 0;
    handlers.steer_chat = () => 'steer-live-queue';
    handlers.withdraw_steer = () => ++withdrawCount === 1 ? withdrawal.promise : 'retired';
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('running turn', {}, null, 'auto');
    const target = bridge.chat.captureSteerTarget(sid);
    await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target });
    await tick();
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('ordinary remove candidate', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target });
    await bridge.chat.sendMessage('ordinary tail', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target });
    bridge.chat.setComposerDraft('occupied composer');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    timers.find(entry => entry.ms === 60000).fn();
    await tick();
    assert.equal(withdrawCount, 1);
    const removeText = cancelChecked ? 'checked follow-up' : 'ordinary remove candidate';
    const item = bridge.state.get('chat').queued.find(entry => entry.text === removeText);
    bridge.chat.removeQueued(item.id);
    withdrawal.resolve('retired');
    await tick();
    await tick();
    assert.deepEqual(sends, ['running turn', cancelChecked ? 'ordinary remove candidate' : 'ordinary tail']);
    assert.equal((bridge.state.get('chat').unsentDrafts || []).some(entry => entry.text === 'checked follow-up'), !cancelChecked);
    assert.equal(bridge.chat.getComposerDraft(), 'occupied composer');
    assert.equal(bridge.state.get('chat').queued.some(entry => entry.text === 'checked follow-up'), false);
  }
}

async function desktopDirectModeRefusalWakesOrdinaryQueue() {
  const { bridge, handlers } = createBridgeHarness();
  const sid = 'direct-mode-refusal-queue';
  let mode = 'auto';
  const refused = deferred();
  const sends = [];
  handlers.get_mode_state = () => ({ mode });
  handlers.chat = args => {
    sends.push(args.message);
    return args.message === 'refused first send' ? refused.promise : '19';
  };
  await bridge.sessions.switchToSession(sid);
  const first = bridge.chat.sendMessage('refused first send', {}, null, 'auto');
  await tick();
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('ordinary next mode', { followUpSessionId: sid }, null, 'yolo', {
    steerTarget: bridge.chat.captureSteerTarget(sid),
  });
  assert.equal(bridge.state.get('chat').queued[0]?.text, 'ordinary next mode');
  refused.reject(new Error('session_mode_changed'));
  await assert.rejects(first, /session_mode_changed/);
  await tick();
  assert.deepEqual(sends, ['refused first send', 'ordinary next mode']);
  assert.equal(bridge.state.get('chat').queued.length, 0);
}

async function desktopQueueIgnoresLateModeAcknowledgments() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-delayed-mode-ack';
  let mode = 'plan';
  let failRead = false;
  let firstAck;
  let nextAck;
  let steerCalls = 0;
  handlers.get_mode_state = () => {
    if (failRead) throw new Error('fixture mode read failed');
    return { mode };
  };
  handlers.chat = ({ message, expectedMode }) => {
    assert.equal(expectedMode, mode);
    if (message === 'first Plan') return new Promise((resolve) => { firstAck = resolve; });
    if (message === 'next YOLO') return new Promise((resolve) => { nextAck = resolve; });
  };
  handlers.steer_chat = () => { steerCalls++; return 'steer-1'; };
  await bridge.sessions.switchToSession(sid);

  const firstSend = bridge.chat.sendMessage('first Plan', {}, null, 'plan');
  await tick();
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('next YOLO', {}, null, 'yolo');
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.equal(typeof nextAck, 'function');

  const buffer = harness.desktopChatBuffer(sid);
  const nextAdmission = buffer.localTurnAdmission;
  const echo = { session_id: sid, content: 'next YOLO' };
  await harness.emit('chat:user_message', echo);
  assert.strictEqual(buffer.deferredRemoteUserEvent?.payload, echo);

  mode = 'plan';
  await bridge.interaction.syncModeState();
  firstAck('3');
  await firstSend;
  assert.strictEqual(buffer.localTurnAdmission, nextAdmission);
  assert.strictEqual(buffer.deferredRemoteUserEvent?.payload, echo,
    'an acknowledgment for the old turn must keep the next turn’s deferred echo');
  failRead = true;
  await bridge.interaction.syncModeState();
  await assert.rejects(bridge.chat.sendMessage('unknown while busy', {}, null, null), /session_mode_changed/);
  assert.equal(bridge.state.get('chat').queued.length, 0);
  failRead = false;
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('another Plan', {}, null, 'plan');
  assert.equal(steerCalls, 0);
  const queued = bridge.state.get('chat').queued[0];
  assert.equal(queued.text, 'another Plan');
  assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, null), false);
  assert.equal(bridge.state.get('chat').queued[0].id, queued.id);
  assert.equal(harness.calls.some((call) => call.cmd === 'cancel_generation'), false);
  nextAck('4');
  await tick();
  assert.equal(buffer.localTurnAdmission.generation, '4');
  assert.equal(buffer.deferredRemoteUserEvent, null);
}

async function desktopLateRejectionKeepsSuccessorStreaming() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-delayed-rejection';
  let mode = 'plan';
  const first = deferred();
  const second = deferred();
  handlers.get_mode_state = () => ({ mode });
  handlers.chat = ({ expectedMode }) => expectedMode === 'plan' ? first.promise : second.promise;
  await bridge.sessions.switchToSession(sid);

  const firstSend = bridge.chat.sendMessage('first Plan', {}, null, 'plan');
  const invalidated = 'send_user_message failed: turn reservation invalidated or no longer active';
  const rejected = assert.rejects(firstSend, error => error === invalidated);
  await tick();
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  assert.equal(await bridge.chat.sendMessage('next YOLO', {}, null, 'yolo'), true);
  await harness.emit('chat:done', {
    session_id: sid,
    generation: 3,
    status: 'Interrupted',
    error: null,
    shell_cleanup_failed: false,
    operation_rejected: false,
  });
  await tick();
  assert.equal(harness.calls.filter(call => call.cmd === 'chat').length, 2);

  second.resolve('4');
  await tick();
  await harness.emit('chat:delta', { session_id: sid, text: 'next' });
  const stream = bridge.state.get('chat').chatItems.find(item => item.type === 'assistant' && item.text === 'next');
  assert.ok(stream, 'the successor is already streaming');
  first.reject(invalidated);
  await rejected;
  await harness.emit('chat:delta', { session_id: sid, text: ' continues' });

  const chat = bridge.state.get('chat');
  assert.equal(chat.busy, true, 'late rejection must keep the successor busy');
  assert.equal(chat.chatItems.find(item => item.id === stream.id)?.text, 'next continues');
  assert.equal(chat.chatItems.some(item => item.type === 'user' && item.text === 'first Plan'), false);
  assert.equal(harness.desktopChatBuffer(sid).localTurnAdmission.generation, '4');
}

async function desktopQueueKeepsStaleHeadDuringModeRefresh() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-stale-queue-head';
  let mode = 'plan';
  let nextRead = null;
  let modeReads = 0;
  const admitted = [];
  handlers.get_mode_state = () => {
    modeReads += 1;
    return nextRead || { mode };
  };
  handlers.chat = ({ message, expectedMode }) => {
    if (expectedMode !== mode) throw new Error('session_mode_changed');
    admitted.push(message);
    return String(admitted.length);
  };
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('first Plan', {}, null, 'plan');
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('queued under YOLO', {}, null, 'yolo');
  mode = 'plan';
  let finishRefresh;
  nextRead = new Promise((resolve) => { finishRefresh = resolve; });
  const readsBeforeRejection = modeReads;
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  const staleHead = bridge.state.get('chat').queued[0];
  assert.equal(staleHead.modeChanged, true, 'restore the old head while the refresh is pending');
  assert.equal(modeReads, readsBeforeRejection + 1, 'a rejected queued send must refresh the active mode');
  await bridge.chat.sendMessage('next Plan', {}, null, 'plan');
  assert.deepEqual(admitted, ['first Plan']);
  bridge.chat.removeQueued(staleHead.id);
  await tick();
  assert.deepEqual(admitted, ['first Plan', 'next Plan']);
  finishRefresh({ mode });
}

async function desktopQueueResumesInItsConfirmedMode(includeHeld = false) {
  const timers = [];
  const harness = includeHeld ? createBridgeHarness(null, {
    setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
    clearTimeout() {},
  }) : createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-confirm-queue-mode';
  let mode = 'yolo';
  const admitted = [];
  handlers.get_mode_state = () => ({ mode });
  handlers.set_plan_mode_next = () => { throw new Error('mode_switch_failed'); };
  handlers.exit_plan_to_yolo = () => ({ mode: 'yolo' });
  handlers.chat = ({ message, expectedMode }) => {
    if (expectedMode !== mode) throw new Error('session_mode_changed');
    admitted.push({ message, expectedMode });
    return String(admitted.length);
  };
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('active YOLO', {}, null, 'yolo');
  if (includeHeld) {
    handlers.steer_chat = () => new Promise(() => {});
    await bridge.chat.sendMessage('checked held follow-up', { followUpSessionId: sid }, null, 'yolo', {
      steerTarget: bridge.chat.captureSteerTarget(sid),
    });
    await tick();
    timers.find(entry => entry.ms === 25000).fn();
    await tick();
    assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
  }
  mode = 'plan';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('first queued Plan', {}, null, 'plan');
  await bridge.chat.sendMessage('second queued Plan', {}, null, 'plan');

  mode = 'yolo';
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  const queue = () => bridge.state.get('chat').queued.filter(item => !item.unconfirmed);
  assert.equal(queue()[0]?.modeChanged, true, 'native refusal parks the queue head');
  await bridge.interaction.exitPlanToYolo(sid);
  await bridge.interaction.setPlanModeNext();
  assert.equal(queue()[0]?.modeChanged, true, 'other modes and failed switches cannot resume the head');
  assert.equal(admitted.length, 1);

  mode = 'plan';
  await bridge.interaction.syncModeState();
  assert.equal(queue()[0]?.modeChanged, true, 'a background refresh does not confirm a resend');
  assert.equal(admitted.length, 1);

  const parked = queue()[0];
  await bridge.interaction.syncModeState({ sessionId: sid, itemId: parked.id + 1, mode: 'plan' });
  assert.equal(admitted.length, 1, 'a replaced queue head cannot reuse the click');

  // Execute the actual menu callback and its ChatView handler with the bridge
  // harness. Selecting the current Plan mode must read, not reset the plan.
  const controls = fs.readFileSync(path.join(__dirname, '..', 'src', 'features', 'chat', 'composer-controls.jsx'), 'utf8');
  const switchBody = controls.slice(controls.indexOf('async function switchTo(target)'), controls.indexOf('const optCls', controls.indexOf('async function switchTo(target)')));
  const handlerBody = indexHtml.slice(indexHtml.indexOf('const parkedQueueHead = '), indexHtml.indexOf('// The plan-stuck card', indexHtml.indexOf('const parkedQueueHead = ')));
  assert.match(indexHtml, /<ComposerModeChip[^>]+onSwitch=\{handleModeChipSwitch\}[^>]+reconfirmCurrentMode=\{reconfirmCurrentMode\}/);
  const bs = bridge.state.get('chat');
  const selectMode = vm.runInNewContext(
    handlerBody + '\nconst onSwitch = handleModeChipSwitch;\n' + switchBody + '\nswitchTo',
    {
      bs, bridge, activeSessionId: sid, ms: bs.modeState, isPlan: true, modeConfirmed: true, activeMode: bs.modeState.mode,
      busy: false, setOpen() {},
    },
  );
  const callsBeforeClick = harness.calls.length;
  await selectMode('plan');
  await tick();
  assert.ok(harness.calls.slice(callsBeforeClick).some((call) => call.cmd === 'get_mode_state'));
  assert.equal(harness.calls.slice(callsBeforeClick).some((call) => call.cmd === 'set_plan_mode_next'), false);
  assert.deepEqual(admitted[1], { message: 'first queued Plan', expectedMode: 'plan' });
  assert.equal(queue()[0]?.text, 'second queued Plan');
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  assert.deepEqual(admitted[2], { message: 'second queued Plan', expectedMode: 'plan' });
  assert.equal(queue().length, 0);
  assert.equal(bridge.state.get('chat').queued.length, includeHeld ? 1 : 0);
  if (includeHeld) assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
}

async function desktopExplicitModeSwitchResumesParkedQueue() {
  for (const targetMode of ['auto', 'yolo']) {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = `mode-menu-${targetMode}`;
    let mode = 'plan';
    const admitted = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.set_session_mode = args => {
      mode = args.mode;
      return { state: { mode } };
    };
    handlers.chat = args => {
      if (args.expectedMode !== mode) throw new Error('session_mode_changed');
      admitted.push(args.message);
      return String(admitted.length);
    };
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('running Plan', {}, null, 'plan');
    mode = targetMode;
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('queued next mode', { followUpSessionId: sid }, null, targetMode, {
      steerTarget: bridge.chat.captureSteerTarget(sid),
    });
    mode = 'plan';
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.equal(bridge.state.get('chat').queued[0]?.modeChanged, true);
    await bridge.interaction.setSessionMode(sid, targetMode);
    await tick();
    assert.deepEqual(admitted, ['running Plan', 'queued next mode']);
    assert.equal(bridge.state.get('chat').queued.length, 0);
  }
}

async function desktopPendingGuardrailChangeDoesNotInventMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'guardrail-unconfirmed-mode';
  handlers.get_mode_state = () => { throw new Error('mode read failed'); };
  const guardrail = deferred();
  handlers.set_ask_on_guardrail = () => guardrail.promise;
  await bridge.sessions.switchToSession(sid);
  assert.equal(bridge.state.get('chat').modeState.mode, null);
  const update = bridge.interaction.setAskOnGuardrail(sid, false);
  assert.equal(bridge.state.get('chat').modeState.mode, null);
  guardrail.reject(new Error('guardrail update failed'));
  await update;
  assert.equal(bridge.state.get('chat').modeState.mode, null);
}

async function desktopPlanContinueDoesNotConfirmQueuedYolo() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-plan-continue-parked-queue';
  let mode = 'plan';
  const admitted = [];
  handlers.list_sessions = () => [{ id: sid, title: 'Plan continuation' }];
  handlers.get_mode_state = () => ({ mode });
  handlers.exit_plan_to_yolo = () => { mode = 'yolo'; return { mode }; };
  handlers.chat = ({ message, expectedMode }) => {
    if (expectedMode !== mode) throw new Error('session_mode_changed');
    admitted.push({ message, expectedMode });
    return String(admitted.length);
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('active Plan', {}, null, 'plan');
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('queued YOLO', {}, null, 'yolo');
  mode = 'plan';
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  await harness.emit('chat:tool_end', {
    session_id: sid, id: 'plan-continue-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.ok(card);
  await bridge.interaction.planStuckGo(card.id, sid);
  assert.equal(bridge.state.get('chat').queued[0]?.modeChanged, true,
    'a Plan card action must not confirm a separate parked message');
  assert.equal(admitted.length, 1);

  await bridge.interaction.exitPlanToYolo(sid);
  await tick();
  assert.deepEqual(admitted[1], { message: 'queued YOLO', expectedMode: 'yolo' });
}

async function desktopPlanContinueRetainsCardAfterModeRefusal(mode) {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = `chat-plan-continue-refused-${mode}`;
  let activeMode = 'plan';
  let submissions = 0;
  handlers.list_sessions = () => [{ id: sid, title: 'Plan continuation' }];
  handlers.get_mode_state = () => ({ mode: activeMode });
  handlers.exit_plan_to_yolo = () => { activeMode = 'yolo'; return { mode: activeMode }; };
  handlers.set_session_mode = ({ mode: next }) => { activeMode = next; return { mode: activeMode }; };
  handlers.chat = ({ expectedMode }) => {
    assert.equal(expectedMode, mode);
    if (++submissions === 1) {
      activeMode = 'plan';
      throw new Error('session_mode_changed');
    }
    return '17';
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(sid);
  await harness.emit('chat:tool_end', {
    session_id: sid, id: 'plan-continue-refused-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.ok(card);
  const go = mode === 'auto' ? bridge.interaction.planStuckGoAuto : bridge.interaction.planStuckGo;
  await go(card.id, sid);
  const refused = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
  assert.equal(refused.resolved, false);
  assert.equal(refused.submitting, false);
  await go(card.id, sid);
  const accepted = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
  assert.equal(accepted.resolved, true);
  assert.equal(accepted.submitting, false);
  assert.equal(submissions, 2);
}

async function desktopBackgroundReplyUsesNativeSessionMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-unopened-plan';
  const submissions = [];
  handlers.list_sessions = () => [{ id: sid, title: 'Plan conversation' }];
  handlers.get_mode_state = () => ({ mode: 'plan' });
  handlers.chat = (args) => {
    submissions.push(args);
    if (args.message === 'reply to the Plan session') {
      assert.equal(Object.hasOwn(args, 'expectedMode'), false);
    } else if (args.expectedMode !== 'plan') {
      throw new Error('session_mode_changed');
    }
    return '19';
  };
  await bridge.lifecycle.init();
  const result = await bridge.chat.sendMessageToSession(sid, 'reply to the Plan session');
  assert.equal(result.queued, false);
  assert.equal((await result.completion).ok, true);
  assert.equal(submissions[0].sessionId, sid);
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();
  const explicit = await bridge.chat.sendMessageToSession(sid, 'explicit Plan reply', null, 'plan');
  assert.equal((await explicit.completion).ok, true);
  assert.equal(submissions[1].expectedMode, 'plan');
  const pending = await bridge.chat.sendMessageToSession(sid, 'queued Plan reply', null, 'plan');
  assert.equal(pending.queued, true);
  await bridge.sessions.switchToSession(sid);
  const item = bridge.state.get('chat').queued.find(entry => entry.text === 'queued Plan reply');
  assert.equal(item.requiredVisibleMode, 'plan');
  assert.equal(await bridge.chat.interruptAndSendQueued(sid, item.id, 'yolo'), false);
  assert.equal(submissions.length, 2, 'a mismatched queue zap must not submit the reply');
  assert.equal(harness.calls.filter(call => call.cmd === 'cancel_generation').length, 0,
    'a mismatched queue zap must not cancel the running turn');
  assert.ok(bridge.state.get('chat').queued.some(entry => entry.id === item.id));
}

async function desktopRejectionRestoresItsOwningDraft(errorCode) {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const original = 'chat-origin-mode-mismatch';
  const active = 'chat-active-other-draft';
  let rejectSubmission;
  handlers.get_mode_state = () => ({ mode: 'plan' });
  handlers.chat = () => new Promise((_, reject) => { rejectSubmission = reject; });
  await bridge.sessions.switchToSession(original);
  const submission = bridge.chat.sendMessage('original draft', {}, null, 'plan');
  await tick();
  await bridge.sessions.switchToSession(active);
  bridge.chat.setComposerDraft('separate draft');
  rejectSubmission(new Error(errorCode));
  assert.equal(await submission, 'restored');
  assert.equal(bridge.chat.getComposerDraft(), 'separate draft');
  await bridge.sessions.switchToSession(original);
  assert.equal(bridge.chat.getComposerDraft(), 'original draft');
}

async function desktopReplanRequiresVisiblePlanMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const session = 'plan-retry-visible-mode';
  const submissions = [];
  let nativeMode = 'plan';
  handlers.get_mode_state = () => ({ mode: nativeMode });
  handlers.chat = (args) => {
    submissions.push(args);
    return String(submissions.length);
  };
  handlers.cancel_generation = () => ({ generation: 1, terminal: true });
  await bridge.sessions.switchToSession(session);
  await harness.emit('chat:tool_end', {
    session_id: session, id: 'plan-retry-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.ok(card, 'the original Plan-stuck card must exist');

  nativeMode = 'yolo';
  await bridge.interaction.syncModeState();
  assert.equal(bridge.state.get('chat').modeState.mode, 'yolo');
  nativeMode = 'plan';
  await bridge.interaction.planStuckReplan(card.id);
  assert.equal(submissions.length, 0, 'visible YOLO must decline even if native Plan could admit the prompt');
  assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === card.id)?.resolved, false);

  await bridge.interaction.syncModeState();
  await bridge.interaction.planStuckReplan(card.id);
  assert.deepEqual(submissions.map(({ sessionId, expectedMode }) => [sessionId, expectedMode]), [[session, 'plan']]);

  await harness.emit('chat:tool_end', {
    session_id: session, id: 'plan-retry-next-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  const nextCard = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck' && !item.resolved);
  assert.ok(nextCard, 'the running Plan turn must have a new retry card');
  bridge.chat.setComposerDraft('keep my draft');
  await bridge.interaction.planStuckReplan(nextCard.id);
  assert.equal(submissions.length, 1, 'the generated retry must wait for a fresh admission');
  assert.equal(harness.calls.some((call) => call.cmd === 'steer_chat'), false);
  assert.equal(bridge.chat.getComposerDraft(), 'keep my draft');
  const retry = bridge.state.get('chat').queued.at(-1);
  assert.equal(retry?.expectedMode, 'plan');
  nativeMode = 'yolo';
  await bridge.interaction.syncModeState();
  assert.equal(await bridge.chat.interruptAndSendQueued(session, retry.id, 'yolo'), false);
  assert.equal(await bridge.chat.interruptAndSendQueued(session, retry.id, 'plan'), false);
  assert.equal(harness.calls.some((call) => call.cmd === 'cancel_generation'), false,
    'the lightning action must decline outside Plan before cancelling the active turn');
  assert.equal(bridge.state.get('chat').queued.at(-1)?.id, retry.id);
  assert.equal(submissions.length, 1);
  nativeMode = 'plan';
  await bridge.interaction.syncModeState();
  await harness.emit('chat:done', { session_id: session, status: 'Completed' });
  await tick();
  assert.deepEqual(submissions.map((entry) => entry.expectedMode), ['plan', 'plan']);
}

async function desktopQuietHydrationKeepsThePlanRetryCard() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const session = 'scheduled-plan-card-during-load';
  const loading = deferred();
  const loadStarted = deferred();
  handlers.get_mode_state = () => ({ mode: 'plan' });
  await bridge.sessions.switchToSession(session);
  await harness.emit('chat:tool_end', {
    session_id: session, id: 'scheduled-plan-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  assert.ok(bridge.state.get('chat').chatItems.some((item) => item.type === 'plan_stuck'));

  handlers.load_session = () => {
    loadStarted.resolve();
    return loading.promise;
  };
  const task = { id: 'automation-plan-card', name: 'Plan task', mode: 'agent' };
  const opening = bridge.scheduled.openScheduledRunChat(
    { id: 'run-plan-card', automationId: task.id, sessionId: session, status: 'running', unread: false }, task,
  );
  await loadStarted.promise;
  await harness.emit('chat:done', { session_id: session, generation: 1, status: 'Completed' });
  assert.equal(bridge.state.get('chat').busy, false, 'the turn must finish during the durable load');
  const originalCard = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.equal(originalCard?.resolved, false, 'the retry remains actionable when the turn completes');
  loading.resolve({ metadata: { id: session, title: 'Plan task' }, messages: [], artifacts: [] });
  assert.equal(await opening, true);
  const cards = bridge.state.get('chat').chatItems.filter((item) => item.type === 'plan_stuck');
  assert.equal(cards.length, 1, 'quiet hydration must preserve the retry card exactly once');
  assert.equal(cards[0].resolved, false);
}

async function desktopLateReplanRefusalRestoresTheCard() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const original = 'plan-retry-origin';
  const other = 'plan-retry-other';
  const reply = deferred();
  let submission;
  handlers.get_mode_state = () => ({ mode: 'plan' });
  handlers.chat = (args) => {
    submission = args;
    return reply.promise;
  };
  await bridge.sessions.switchToSession(original);
  await harness.emit('chat:tool_end', {
    session_id: original,
    id: 'plan-unavailable-tool',
    success: false,
    output: 'Tool unavailable in Plan mode',
  });
  const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.ok(card, 'the Plan-mode tool event must create an actionable card');
  const send = bridge.interaction.planStuckReplan(card.id);
  await tick();
  assert.equal(submission?.sessionId, original, 'replan must reach the originating native session');
  await bridge.sessions.switchToSession(other);
  bridge.chat.setComposerDraft('keep the other draft');
  reply.reject(new Error('session_mode_changed'));
  await send;
  assert.equal(bridge.chat.getComposerDraft(), 'keep the other draft');
  await bridge.sessions.switchToSession(original);
  const restoredCard = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
  assert.equal(restoredCard?.resolved, false, 'a late refusal must reopen the original card');
  assert.equal(bridge.chat.getComposerDraft(), '');
}

async function desktopReviewTransferStaysQueuedAfterModeRefusal() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'queued-review-refusal';
  let nativeMode = 'plan';
  const attempts = [];
  handlers.get_mode_state = () => ({ mode: nativeMode });
  handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the fixture' }] });
  handlers.chat = (args) => {
    attempts.push(args);
    // eslint-disable-next-line prefer-promise-reject-errors -- Match the native invoke boundary.
    if (args.expectedMode !== nativeMode) return Promise.reject('session_mode_changed');
    return String(attempts.length);
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('start an existing turn', {}, null, 'plan');
  await bridge.interaction.summonPinvou();
  await tick();
  await bridge.interaction.resolvePinvouReview(
    { issues: ['modify'] }, [{ t: 'fix', text: 'Check the fixture' }],
  );

  const queued = bridge.state.get('chat').queued[0];
  assert.equal(attempts.length, 1, 'the review transfer waits for the running turn');
  assert.equal(queued?.meta?.pinvouTransfer, '品');
  assert.equal(queued.expectedMode, 'plan');
  const { id, payloadText, expectedMode } = queued;

  nativeMode = 'yolo';
  await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
  await tick();

  const queue = bridge.state.get('chat').queued;
  assert.equal(queue.length, 1, 'only the original review transfer remains queued');
  const restored = queue[0];
  assert.equal(attempts.length, 2, 'the review transfer is submitted once when the running turn ends');
  assert.equal(attempts[1].sessionId, sid);
  assert.equal(attempts[1].expectedMode, expectedMode);
  assert.equal(attempts[1].message, payloadText);
  assert.equal(restored.id, id);
  assert.equal(restored.expectedMode, expectedMode);
  assert.equal(restored.payloadText, payloadText);
  assert.equal(restored.meta?.pinvouTransfer, '品');
  assert.equal(restored.modeChanged, true, 'the refused review transfer stays parked for mode confirmation');
}

async function desktopBackgroundEventKeepsAnInFlightReviewTransfer() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const original = 'review-transfer-origin';
  const other = 'review-transfer-background';
  const started = deferred();
  const finishSave = deferred();
  const submissions = [];
  let nativeMode = 'plan';
  handlers.get_mode_state = () => ({ mode: nativeMode });
  handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the result' }] });
  handlers.chat = function (args) {
    submissions.push(args);
    if (args.expectedMode !== nativeMode) throw new Error('session_mode_changed');
    return String(submissions.length);
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(other);
  await bridge.sessions.switchToSession(original);
  await bridge.interaction.summonPinvou();
  await tick();
  handlers.save_session_pinvou_reviews = () => { started.resolve(); return finishSave.promise; };
  const actions = [{ t: 'fix', text: 'Check the result' }];
  const decisions = { issues: ['modify'] };
  const transfer = bridge.interaction.resolvePinvouReview(decisions, actions);
  await started.promise;
  await harness.emit('chat:done', { session_id: other, generation: 1, status: 'Completed' });
  assert.equal(bridge.state.get('interaction').pinvouModal?.transferPending, true);
  nativeMode = 'yolo';
  finishSave.resolve();
  await transfer;
  const retry = bridge.state.get('interaction').pinvouModal;
  assert.equal(retry?.review.issues[0]?.resolution, 'modify');
  assert.equal(retry.transferPending, false);
  assert.equal(retry.transferDispatching, false);
  assert.ok(retry.transferError);
  await bridge.interaction.syncModeState();
  const retryStarted = deferred();
  const finishRetrySave = deferred();
  handlers.save_session_pinvou_reviews = () => { retryStarted.resolve(); return finishRetrySave.promise; };
  const pinnedRetry = bridge.interaction.resolvePinvouReview(decisions, actions, 'yolo');
  await retryStarted.promise;
  nativeMode = 'plan';
  await bridge.interaction.syncModeState();
  finishRetrySave.resolve();
  await pinnedRetry;
  assert.equal(bridge.state.get('interaction').pinvouModal?.requiresModeConfirmation, true);
  await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
  assert.deepEqual(submissions.map(args => [args.sessionId, args.expectedMode]), [
    [original, 'plan'], [original, 'yolo'], [original, 'plan'],
  ]);
  assert.equal(bridge.state.get('interaction').pinvouModal, null);
}

async function desktopLateReviewFailureKeepsBothDrafts() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const origin = 'review-transfer-late-failure-origin';
  const other = 'review-transfer-late-failure-other';
  const dispatched = deferred();
  const reply = deferred();
  handlers.get_mode_state = () => ({ mode: 'plan' });
  handlers.summon_pinvou = () => ({
    issues: [{ title: 'Check the result' }], recommendations: [], coverage: [],
  });
  handlers.save_session_pinvou_reviews = () => null;
  handlers.chat = (args) => {
    dispatched.resolve(args);
    return reply.promise;
  };

  await bridge.sessions.switchToSession(origin);
  bridge.chat.setComposerDraft('source draft');
  await bridge.interaction.summonPinvou(null, 'review');
  const transfer = bridge.interaction.resolvePinvouReview(
    { issues: ['modify'] }, [{ t: 'fix', text: 'Check the result' }], 'plan',
  );
  assert.equal((await dispatched.promise).sessionId, origin);
  await bridge.sessions.switchToSession(other);
  bridge.chat.setComposerDraft('separate draft');
  reply.reject(new Error('session_turn_in_progress'));
  await transfer;
  assert.equal(bridge.chat.getComposerDraft(), 'separate draft');
  await bridge.sessions.switchToSession(origin);
  assert.equal(bridge.chat.getComposerDraft(), 'source draft');
}

async function desktopReviewCanCloseWhileSavingBeforeDispatch() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const session = 'review-transfer-close';
  const firstSave = deferred();
  const saveStarted = deferred();
  const dispatch = deferred();
  const dispatchStarted = deferred();
  const submissions = [];
  const issue = { text: 'Check the result' };
  handlers.get_mode_state = () => ({ mode: 'plan' });
  handlers.summon_pinvou = () => ({ issues: [{ ...issue }] });
  handlers.chat = (args) => {
    submissions.push(args);
    dispatchStarted.resolve();
    return dispatch.promise;
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(session);
  await bridge.interaction.summonPinvou();
  await tick();
  handlers.save_session_pinvou_reviews = (args) => {
    saveStarted.resolve(args);
    return firstSave.promise;
  };
  const decisions = { issues: ['modify'] };
  const actions = [{ t: 'fix', text: issue.text }];
  const closing = bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
  const saving = await saveStarted.promise;
  assert.equal(saving.sessionId, session);
  assert.equal(saving.reviews[0].review.issues[0].resolution, 'modify');
  const pendingSave = bridge.state.get('interaction').pinvouModal;
  assert.equal(pendingSave?.transferPending, true);
  assert.equal(Boolean(pendingSave?.transferDispatching), false);
  bridge.interaction.dismissPinvouReview();
  assert.equal(bridge.state.get('interaction').pinvouModal, null);
  handlers.save_session_pinvou_reviews = () => {};
  await bridge.interaction.summonPinvou();
  assert.ok(bridge.state.get('interaction').pinvouModal?.review);
  firstSave.resolve();
  await closing;
  assert.equal(submissions.length, 0, 'an intentionally closed review must not dispatch after saving');
  const currentReview = bridge.state.get('interaction').pinvouModal?.review;
  assert.ok(currentReview, 'late save must keep the newer modal');
  assert.equal(currentReview.issues[0].resolution, undefined, 'late save must not change the newer review');

  let notificationFailed = false;
  const unsubscribe = bridge.state.subscribe('interaction', ({ pinvouModal }) => {
    if (pinvouModal?.transferDispatching && !notificationFailed) {
      notificationFailed = true;
      throw new Error('subscriber failed before review dispatch');
    }
  });
  await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
  unsubscribe();
  assert.equal(notificationFailed, true);
  assert.equal(submissions.length, 0, 'notification failure must not leave a send running behind an unsent error');
  assert.equal(bridge.state.get('interaction').pinvouModal?.transferError, 'unsent');

  const transferring = bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
  await dispatchStarted.promise;
  const pendingDispatch = bridge.state.get('interaction').pinvouModal;
  assert.equal(pendingDispatch?.transferPending, true);
  bridge.interaction.dismissPinvouReview();
  assert.equal(bridge.state.get('interaction').pinvouModal?.transferDispatching, true,
    'closing must not discard the review while the send result is still unknown');
  await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
  assert.equal(submissions.length, 1, 'a second click while sending must not dispatch twice');
  dispatch.resolve('admitted');
  await transferring;
  assert.equal(bridge.state.get('interaction').pinvouModal, null);
}

async function webBackgroundEventKeepsAnInFlightReviewTransfer() {
  const harness = createBridgeHarness(null, {
    bridgeKind: 'web',
    webSupportedCommands: ['web_access_chat', 'web_access_load_session_chunk',
      'web_access_list_sessions', 'summon_pinvou', 'save_session_pinvou_reviews'],
  });
  const { bridge, handlers } = harness;
  const active = 'web-review-active';
  const background = 'web-review-background';
  const save = deferred();
  let snapshot;
  const submissions = [];
  handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the result' }] });
  handlers.web_access_chat = (args) => { submissions.push(args); };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(background);
  await bridge.sessions.switchToSession(active);
  await bridge.interaction.summonPinvou();
  await tick();
  assert.ok(bridge.state.get('interaction').pinvouModal?.review, 'the visible review must be open before transfer');
  handlers.save_session_pinvou_reviews = (args) => {
    snapshot = args;
    return save.promise;
  };
  const transfer = bridge.interaction.resolvePinvouReview(
    { issues: ['modify'] }, [{ t: 'fix', text: 'Check the result' }],
  );
  await tick();
  assert.equal(snapshot?.sessionId, active, 'save the decisions from the visible session');
  await harness.emit('chat:done', { session_id: background, status: 'Completed' });
  assert.equal(bridge.state.get('interaction').pinvouModal?.transferPending, true,
    'background turn projection must keep the visible review pending');
  assert.equal(submissions.length, 0, 'the review must remain unsent while its save is pending');
  save.resolve();
  await transfer;
  assert.deepEqual(submissions.map(({ sessionId }) => sessionId), [active]);
  assert.equal(bridge.state.get('interaction').pinvouModal, null);
}

async function webNavigationReopensReplanWithoutRestoringItsPrompt(snapshotUnavailable = false, modeAfterReturn = 'plan') {
  const harness = createBridgeHarness(null, {
    bridgeKind: 'web',
    webSupportedCommands: ['web_access_chat', 'web_access_load_session_chunk',
      'web_access_list_sessions', 'get_mode_state'],
    setTimeout: (callback, delay) => delay === 250 ? setImmediate(callback) : setTimeout(callback, delay),
  });
  const { bridge, handlers, calls } = harness;
  const original = 'web-replan-origin';
  const other = 'web-replan-other';
  const snapshot = deferred();
  let waitingForSnapshot = false;
  let refuseSnapshot = false;
  let currentMode = 'plan';
  handlers.get_mode_state = () => ({ mode: currentMode });
  const sessionChunk = (id) => {
    const bytes = Buffer.from(JSON.stringify({
      metadata: { id, title: id },
      messages: [],
      artifacts: [],
      transcript_revision: 'web-replan-revision',
    }));
    return { download_id: id, offset: 0, total: bytes.length, data_base64: bytes.toString('base64'), eof: true };
  };
  handlers.web_access_load_session_chunk = ({ id }) => {
    if (id === original && refuseSnapshot) throw new Error('snapshot unavailable');
    if (id === original && waitingForSnapshot) return snapshot.promise;
    return sessionChunk(id);
  };
  await bridge.sessions.switchToSession(original);
  bridge.chat.setComposerDraft('keep the original draft');
  await harness.emit('chat:tool_end', {
    session_id: original, id: 'web-plan-tool', success: false, output: 'Tool unavailable in Plan mode',
  });
  const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.ok(card, 'the Web Plan-mode tool event must create an actionable card');
  waitingForSnapshot = true;
  const countOriginLoads = () => calls.filter(({ cmd, args }) =>
    cmd === 'web_access_load_session_chunk' && args.id === original).length;
  const initialLoads = countOriginLoads();
  await harness.emit('chat:done', { session_id: original, status: 'Completed' });
  await tick();
  assert.ok(countOriginLoads() > initialLoads, 'the Web bridge must be waiting for the original authority snapshot');
  const sent = bridge.interaction.planStuckReplan(card.id);
  assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === card.id)?.resolved, true);
  const typed = bridge.chat.sendMessage('ordinary message');
  await bridge.sessions.switchToSession(other);
  bridge.chat.setComposerDraft('keep the other draft');
  waitingForSnapshot = false;
  if (snapshotUnavailable) {
    refuseSnapshot = true;
    snapshot.reject(new Error('snapshot unavailable'));
  } else {
    snapshot.resolve(sessionChunk(original));
  }
  await sent;
  assert.equal(await typed, 'restored', 'regular Web sends must still restore the user text');
  assert.equal(calls.some(({ cmd }) => cmd === 'web_access_chat' || cmd === 'chat'), false);
  assert.equal(bridge.chat.getComposerDraft(), 'keep the other draft');
  refuseSnapshot = false;
  currentMode = modeAfterReturn;
  await bridge.sessions.switchToSession(original);
  assert.equal(bridge.chat.getComposerDraft(), 'keep the original draft\nordinary message');
  const reopened = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
  assert.equal(reopened?.resolved, false, 'the original Web replan card must be available for explicit retry');
  if (modeAfterReturn !== 'plan') {
    assert.equal(bridge.state.get('chat').modeState.mode, modeAfterReturn);
    await bridge.interaction.planStuckReplan(reopened.id);
    assert.equal(calls.some(({ cmd }) => cmd === 'web_access_chat' || cmd === 'chat'), false,
      'returning to a session in a different mode must not dispatch the Plan action');
    currentMode = 'plan';
    await bridge.interaction.syncModeState();
    assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === reopened.id)?.resolved, false);
  }
  await bridge.interaction.planStuckReplan(reopened.id);
  const retried = calls.filter(({ cmd }) => cmd === 'web_access_chat');
  assert.equal(retried.length, 1, 'the reopened card can dispatch exactly once when explicitly retried');
  assert.equal(retried[0].args.sessionId, original, 'the explicit retry must target the original session');
  assert.equal(bridge.chat.getComposerDraft(), 'keep the original draft\nordinary message');
}

async function desktopLightningDoesNotFallBackToItsOldMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-zap-mode-mismatch';
  let mode = 'plan';
  const submittedModes = [];
  handlers.get_mode_state = () => ({ mode });
  let lastText;
  handlers.chat = ({ expectedMode, message }) => {
    lastText = message;
    submittedModes.push(expectedMode);
    // eslint-disable-next-line prefer-promise-reject-errors -- Tauri rejects with a bare string.
    if (expectedMode !== mode) return Promise.reject('session_mode_changed');
    return String(submittedModes.length);
  };
  handlers.cancel_generation = () => ({ terminal: true, generation: 1 });
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('current turn', {}, null, 'plan');
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('queued command', {}, null, 'yolo');
  const queued = bridge.state.get('chat').queued[0];
  assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, 'plan'), false);
  await tick();
  assert.deepEqual(submittedModes, ['plan', 'plan']);
  assert.ok(bridge.state.get('chat').chatItems.some((item) =>
    item.turnErrorNotice && item.text.includes('已保留排队消息')),
  'a refused zap must explain that the queued message is still available');
  assert.equal(bridge.state.get('chat').queued[0]?.id, queued.id);
  assert.equal(bridge.state.get('chat').queued[0].modeChanged, true);
  assert.equal(await bridge.chat.editQueued(sid, queued.id, 'edited queued command'), true);
  await tick();
  const edited = bridge.state.get('chat').queued[0];
  assert.equal(edited.text, 'edited queued command');
  assert.equal(edited.expectedMode, queued.expectedMode);
  assert.equal(edited.modeChanged, true);
  assert.deepEqual(submittedModes, ['plan', 'plan'], 'editing alone must not send the parked item');
  assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, 'yolo'), true);
  assert.equal(lastText, 'edited queued command');
  assert.deepEqual(submittedModes, ['plan', 'plan', 'yolo']);
  assert.equal(bridge.state.get('chat').queued.length, 0);
}

async function desktopFailedNonHeadLightningPreservesQueue(removePreceding) {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const sid = 'chat-zap-non-head-mode-mismatch';
  let mode = 'plan';
  const submissions = [];
  const cancel = deferred();
  const cancelStarted = deferred();
  handlers.get_mode_state = () => ({ mode });
  handlers.chat = ({ expectedMode, message }) => {
    submissions.push({ expectedMode, message });
    // eslint-disable-next-line prefer-promise-reject-errors -- Match the native invoke boundary.
    if (expectedMode !== mode) return Promise.reject('session_mode_changed');
    return String(submissions.length);
  };
  handlers.cancel_generation = () => {
    cancelStarted.resolve();
    return cancel.promise;
  };
  await bridge.lifecycle.init();
  await bridge.sessions.switchToSession(sid);
  await bridge.chat.sendMessage('current turn', {}, null, 'plan');
  mode = 'yolo';
  await bridge.interaction.syncModeState();
  await bridge.chat.sendMessage('first in queue', {}, null, 'yolo');
  await bridge.chat.sendMessage('second in queue', {}, null, 'yolo');
  await bridge.chat.sendMessage('third in queue', {}, null, 'yolo');
  const [first, second, third] = bridge.state.get('chat').queued;
  const zap = bridge.chat.interruptAndSendQueued(sid, second.id, 'plan');
  await cancelStarted.promise;
  if (removePreceding) {
    bridge.chat.removeQueued(first.id);
    harness.emit('chat:done', { session_id: sid, generation: 1 });
  }
  cancel.resolve({ terminal: true, generation: 1 });
  assert.equal(await zap, false);
  await tick();
  const expected = [
    { expectedMode: 'plan', message: 'current turn' },
    { expectedMode: 'plan', message: 'second in queue' },
  ];
  if (!removePreceding) expected.push({ expectedMode: 'yolo', message: 'first in queue' });
  assert.deepEqual(submissions, expected);
  const remaining = bridge.state.get('chat').queued;
  assert.deepEqual(Array.from(remaining, item => item.id), [second.id, third.id]);
  assert.equal(remaining[0].modeChanged, true);
}

async function desktopMaterializedDraftDoesNotPublishAnUnconfirmedMode() {
  const harness = createBridgeHarness();
  const { bridge, handlers } = harness;
  const submitted = [];
  let confirmMode;
  handlers.create_session = () => ({ id: 'chat-bound-draft-mode' });
  handlers.get_mode_state = () => new Promise((resolve) => { confirmMode = resolve; });
  handlers.chat = ({ expectedMode }) => { submitted.push(expectedMode); };
  bridge.sessions.setDraftWorkspace('D:/fixture-bound');
  assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
  const send = bridge.chat.sendMessage('first bound message', {}, null, 'plan');
  await tick();
  assert.equal(typeof confirmMode, 'function');
  assert.equal(bridge.state.get('chat').modeState.mode, null);
  assert.deepEqual(submitted, []);
  confirmMode({ mode: 'plan' });
  assert.equal(await send, true);
  assert.deepEqual(submitted, ['plan']);

  confirmMode = null;
  const open = bridge.sessions.switchToSession('chat-uncached-plan');
  await tick();
  assert.equal(typeof confirmMode, 'function');
  bridge.chat.prefillComposer('separate draft');
  assert.equal(bridge.state.get('chat').modeState.mode, null);
  confirmMode({ mode: 'plan' });
  await open;
  assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
}

async function remoteAcceptPlanConvergesAcrossClients() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let backendMode = "plan";
  const planSnapshot = {
    explanation: "execute the approved work",
    items: [{ step: "ship it", status: "pending" }],
  };
  harness.handlers.get_mode_state = function () { return { mode: backendMode }; };
  await bridge.sessions.switchToSession("chat-remote-plan-accept");
  harness.emit("chat:plan_ready", {
    session_id: "chat-remote-plan-accept",
    plan_id: "plan-ticket-remote-accept",
    mode_state: { mode: "plan" },
    plan_snapshot: planSnapshot,
  });
  const activePlan = bridge.state.get('chat').chatItems.find(function (item) {
    return item.type === "plan_card" && item.cardState === "active";
  });
  assert.ok(activePlan, "the remote-accept regression needs one actionable plan card");
  assert.strictEqual(activePlan.planId, "plan-ticket-remote-accept", "plan_ready must retain its backend ticket");

  backendMode = "yolo";
  harness.emit("chat:user_message", {
    session_id: "chat-remote-plan-accept",
    content: "✅ 就这么干",
    operation: "append",
    action: "accept_plan",
    plan_id: "plan-ticket-remote-accept",
    mode_state: { mode: "yolo" },
    base_transcript_revision: "plan-before-accept",
  });
  const admitted = bridge.state.getMany(['sessions', 'chat']);
  const admittedPlan = admitted.chatItems.find(function (item) { return item.id === activePlan.id; });
  assert.ok(admittedPlan && admittedPlan.resolved, "a remote accept must resolve the local active plan immediately");
  assert.notStrictEqual(admittedPlan.cardState, "active", "a remote accepted plan must stop being actionable");
  assert.strictEqual(admitted.modeState.mode, "yolo", "the accept event must synchronize the shared mode");
  assert.strictEqual(
    admitted.chatItems.filter(function (item) { return item.type === "user" && item.text === "✅ 就这么干"; }).length,
    1,
    "the remote admission should render exactly one user echo"
  );

  harness.handlers.load_session = function (args) {
    return {
      metadata: { id: args.id, title: "Remote accepted plan" },
      messages: [
        {
          role: "assistant",
          content: [{ type: "tool_use", id: "plan-tool-remote", name: "update_plan", input: {} }],
        },
        {
          role: "user",
          content: [{
            type: "tool_result",
            tool_use_id: "plan-tool-remote",
            content: "Plan updated:\n" + JSON.stringify(planSnapshot),
          }],
        },
        { role: "user", content: [{ type: "text", text: "✅ 就这么干" }] },
        { role: "assistant", content: [{ type: "text", text: "approved work complete" }] },
      ],
      artifacts: [],
      transcript_revision: "plan-after-accept",
    };
  };
  harness.emit("chat:transcript_committed", {
    session_id: "chat-remote-plan-accept",
    transcript_revision: "plan-after-accept",
  });
  harness.emit("chat:done", { session_id: "chat-remote-plan-accept" });
  await tick();
  await tick();

  const terminal = bridge.state.getMany(['sessions', 'chat']);
  const terminalPlans = terminal.chatItems.filter(function (item) { return item.type === "plan_card"; });
  assert.strictEqual(terminalPlans.length, 1, "terminal authority hydrate must not duplicate the resolved plan card");
  assert.ok(
    terminalPlans.every(function (item) { return item.resolved && item.cardState !== "active"; }),
    "the authoritative plan history must contain no stale action button"
  );
  assert.strictEqual(
    terminalPlans[0].planId,
    "plan-ticket-remote-accept",
    "terminal authority hydrate must carry the resolved ticket onto the durable plan card"
  );
  assert.strictEqual(terminal.modeState.mode, "yolo", "terminal hydrate must retain the accepted Yolo mode");
  assert.strictEqual(
    terminal.chatItems.filter(function (item) { return item.type === "user" && item.text === "✅ 就这么干"; }).length,
    1,
    "authority hydrate must replace, not duplicate, the remote user echo"
  );
}

async function activePlanSurvivesUnrelatedTerminalHydrate() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.handlers.get_mode_state = function () { return { mode: "plan" }; };
  await bridge.sessions.switchToSession("chat-active-plan-survives");
  harness.emit("chat:plan_ready", {
    session_id: "chat-active-plan-survives",
    plan_id: "plan-ticket-active-survives",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "still awaiting approval", status: "pending" }] },
  });
  harness.emit("chat:user_message", {
    session_id: "chat-active-plan-survives",
    content: "one more clarification",
    operation: "append",
    base_transcript_revision: "active-plan-before-followup",
  });
  harness.handlers.load_session = function (args) {
    return {
      metadata: { id: args.id, title: "Active plan survives" },
      messages: [
        { role: "user", content: [{ type: "text", text: "one more clarification" }] },
        { role: "assistant", content: [{ type: "text", text: "clarification noted" }] },
      ],
      artifacts: [],
      transcript_revision: "active-plan-after-followup",
    };
  };
  harness.emit("chat:done", { session_id: "chat-active-plan-survives" });
  await tick();
  await tick();
  const plans = bridge.state.get('chat').chatItems.filter(function (item) { return item.type === "plan_card"; });
  assert.strictEqual(plans.length, 1, "an unrelated terminal hydrate must retain the genuinely active plan");
  assert.strictEqual(plans[0].cardState, "active");
  assert.strictEqual(plans[0].resolved, false);
}

async function activePlanHydrateMigratesTicketWithoutDuplicate() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "chat-active-plan-hydrate";
  const planId = "plan-ticket-active-hydrate";
  const planSnapshot = {
    explanation: "hydrate the canonical plan card",
    items: [{ step: "keep one actionable card", status: "pending" }],
  };
  harness.handlers.get_mode_state = function () { return { mode: "plan" }; };
  await bridge.sessions.switchToSession(sessionId);
  harness.emit("chat:turn_started", { session_id: sessionId });
  harness.emit("chat:plan_ready", {
    session_id: sessionId,
    plan_id: planId,
    mode_state: { mode: "plan" },
    plan_snapshot: planSnapshot,
  });
  harness.handlers.load_session = function (args) {
    return {
      metadata: { id: args.id, title: "Active plan hydrate" },
      messages: [
        { role: "user", content: [{ type: "text", text: "make a plan" }] },
        {
          role: "assistant",
          content: [{ type: "tool_use", id: "plan-tool-active-hydrate", name: "update_plan", input: {} }],
        },
        {
          role: "user",
          content: [{
            type: "tool_result",
            tool_use_id: "plan-tool-active-hydrate",
            content: "Plan updated:\n" + JSON.stringify(planSnapshot),
          }],
        },
      ],
      artifacts: [],
      transcript_revision: "active-plan-hydrate-final",
    };
  };
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();

  const hydratedPlans = bridge.state.get('chat').chatItems.filter(function (item) {
    return item.type === "plan_card";
  });
  assert.strictEqual(
    hydratedPlans.length,
    1,
    "plan_ready followed by its durable transcript must render one canonical plan card"
  );
  assert.strictEqual(hydratedPlans[0].planId, planId, "hydrate must migrate the live plan ticket");
  assert.strictEqual(hydratedPlans[0].cardState, "active", "the canonical hydrated card must remain actionable");
  assert.strictEqual(hydratedPlans[0].resolved, false);

  harness.handlers.accept_plan = function (args) {
    assert.strictEqual(args.sessionId, sessionId);
    assert.strictEqual(args.planId, planId, "the migrated ticket must reach accept_plan unchanged");
    return { mode: "yolo" };
  };
  await bridge.interaction.acceptPlan(
    hydratedPlans[0].id,
    hydratedPlans[0].planMarkdown,
    undefined,
    hydratedPlans[0].planId
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "accept_plan"; }).length,
    1,
    "the deduplicated canonical plan card must still be executable"
  );
}

async function planNotActiveRollbackFreezesStaleCard() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let backendMode = "plan";
  harness.handlers.get_mode_state = function () { return { mode: backendMode }; };
  harness.handlers.accept_plan = function (args) {
    assert.strictEqual(args.planId, "plan-ticket-stale", "accept_plan must carry the exact plan ticket");
    throw new Error("accept_plan: plan_not_active");
  };
  await bridge.sessions.switchToSession("chat-stale-plan");
  harness.emit("chat:plan_ready", {
    session_id: "chat-stale-plan",
    plan_id: "plan-ticket-stale",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "stale work", status: "pending" }] },
  });
  const plan = bridge.state.get('chat').chatItems.find(function (item) { return item.type === "plan_card"; });
  assert.ok(plan && plan.cardState === "active");
  backendMode = "yolo";
  await bridge.interaction.acceptPlan(plan.id, plan.planMarkdown, undefined, plan.planId);
  const rolledBack = bridge.state.getMany(['sessions', 'chat']);
  const stalePlan = rolledBack.chatItems.find(function (item) { return item.id === plan.id; });
  assert.ok(stalePlan && stalePlan.resolved, "plan_not_active must freeze the stale local card");
  assert.notStrictEqual(stalePlan.cardState, "active", "plan_not_active must never restore an old action button");
  assert.strictEqual(rolledBack.modeState.mode, "yolo", "plan_not_active must resynchronize backend mode");
}

async function planTicketCommandsAndRemoteDiscardConverge() {
  const localHarness = createBridgeHarness();
  const localBridge = localHarness.bridge;
  localHarness.handlers.get_mode_state = function () { return { mode: "plan" }; };
  localHarness.handlers.discard_plan = function (args) {
    assert.strictEqual(args.sessionId, "chat-local-plan-discard");
    assert.strictEqual(args.planId, "plan-ticket-local-discard", "discard_plan must carry the exact plan ticket");
    return { mode: "plan" };
  };
  await localBridge.sessions.switchToSession("chat-local-plan-discard");
  localHarness.emit("chat:plan_ready", {
    session_id: "chat-local-plan-discard",
    plan_id: "plan-ticket-local-discard",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "discard locally", status: "pending" }] },
  });
  const localPlan = localBridge.state.get('chat').chatItems.find(function (item) { return item.type === "plan_card"; });
  await localBridge.interaction.discardPlan(localPlan.id, localPlan.planId);
  assert.strictEqual(
    localHarness.calls.filter(function (call) { return call.cmd === "discard_plan"; }).length,
    1,
    "one local discard should issue exactly one ticketed command"
  );
  await localBridge.interaction.acceptPlan(localPlan.id, localPlan.planMarkdown, undefined, localPlan.planId);
  assert.strictEqual(
    localHarness.calls.filter(function (call) { return call.cmd === "accept_plan"; }).length,
    0,
    "a locally discarded card must not be executable again"
  );

  const remoteHarness = createBridgeHarness();
  const remoteBridge = remoteHarness.bridge;
  remoteHarness.handlers.get_mode_state = function () { return { mode: "plan" }; };
  await remoteBridge.sessions.switchToSession("chat-remote-plan-discard");
  remoteHarness.emit("chat:plan_ready", {
    session_id: "chat-remote-plan-discard",
    plan_id: "plan-ticket-remote-discard",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "discard remotely", status: "pending" }] },
  });
  const remotePlan = remoteBridge.state.get('chat').chatItems.find(function (item) { return item.type === "plan_card"; });
  const userCountBefore = remoteBridge.state.get('chat').chatItems.filter(function (item) { return item.type === "user"; }).length;
  remoteHarness.emit("chat:plan_resolved", {
    session_id: "chat-remote-plan-discard",
    plan_id: "plan-ticket-remote-discard",
    mode_state: { mode: "plan" },
  });
  const remotelyResolved = remoteBridge.state.get('chat');
  const resolvedCard = remotelyResolved.chatItems.find(function (item) { return item.id === remotePlan.id; });
  assert.ok(resolvedCard && resolvedCard.resolved && resolvedCard.cardState === "frozen",
    "chat:plan_resolved must immediately freeze the matching remote card");
  assert.strictEqual(remotelyResolved.busy, false, "discard resolution must not create a model turn");
  assert.strictEqual(
    remotelyResolved.chatItems.filter(function (item) { return item.type === "user"; }).length,
    userCountBefore,
    "discard resolution must not synthesize a user bubble"
  );
  assert.strictEqual(remotelyResolved.modeState.mode, "plan", "discard resolution must apply its mode snapshot");
  await remoteBridge.interaction.acceptPlan(remotePlan.id, remotePlan.planMarkdown, undefined, remotePlan.planId);
  assert.strictEqual(
    remoteHarness.calls.filter(function (call) { return call.cmd === "accept_plan"; }).length,
    0,
    "a remotely discarded ticket must not reach accept_plan"
  );
}

async function discardPlanFailureRollbackFollowsTicketAuthority() {
  const transientHarness = createBridgeHarness();
  const transientBridge = transientHarness.bridge;
  transientHarness.handlers.get_mode_state = function () { return { mode: "plan" }; };
  transientHarness.handlers.discard_plan = function () { throw new Error("relay temporarily unavailable"); };
  await transientBridge.sessions.switchToSession("chat-discard-transient");
  transientHarness.emit("chat:plan_ready", {
    session_id: "chat-discard-transient",
    plan_id: "plan-ticket-discard-transient",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "retry discard", status: "pending" }] },
  });
  const transientPlan = transientBridge.state.get('chat').chatItems.find(function (item) { return item.type === "plan_card"; });
  await transientBridge.interaction.discardPlan(transientPlan.id, transientPlan.planId);
  const restoredPlan = transientBridge.state.get('chat').chatItems.find(function (item) { return item.id === transientPlan.id; });
  assert.ok(restoredPlan && restoredPlan.cardState === "active" && restoredPlan.resolved === false,
    "a definite transient discard failure must restore the still-valid ticket");

  const staleHarness = createBridgeHarness();
  const staleBridge = staleHarness.bridge;
  let backendMode = "plan";
  staleHarness.handlers.get_mode_state = function () { return { mode: backendMode }; };
  staleHarness.handlers.discard_plan = function () { throw new Error("discard_plan: plan_not_active"); };
  await staleBridge.sessions.switchToSession("chat-discard-stale");
  staleHarness.emit("chat:plan_ready", {
    session_id: "chat-discard-stale",
    plan_id: "plan-ticket-discard-stale",
    mode_state: { mode: "plan" },
    plan_snapshot: { items: [{ step: "already resolved", status: "pending" }] },
  });
  const stalePlan = staleBridge.state.get('chat').chatItems.find(function (item) { return item.type === "plan_card"; });
  backendMode = "yolo";
  await staleBridge.interaction.discardPlan(stalePlan.id, stalePlan.planId);
  const frozenPlan = staleBridge.state.get('chat').chatItems.find(function (item) { return item.id === stalePlan.id; });
  assert.ok(frozenPlan && frozenPlan.cardState === "frozen" && frozenPlan.resolved,
    "plan_not_active must keep the stale discard ticket frozen");
  assert.strictEqual(staleBridge.state.get('chat').modeState.mode, "yolo",
    "plan_not_active discard must resynchronize the authoritative mode");
}

async function failedRunningOpenRollsBackOnlyItsProvisionalBusy() {
  const failedLoadHarness = createBridgeHarness();
  await failedLoadHarness.bridge.sessions.switchToSession("chat-origin");
  failedLoadHarness.handlers.load_session = function (args) {
    if (args.id === "sched-open-load-fails") throw new Error("scheduled load failed");
    return { metadata: { id: args.id, title: "Origin" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await failedLoadHarness.bridge.scheduled.openScheduledRunChat({
    id: "run-open-load-fails",
    automationId: "automation-open-load-fails",
    sessionId: "sched-open-load-fails",
    status: "running",
  }, { name: "Load failure task" }), false);
  assert.strictEqual(failedLoadHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, "chat-origin");
  assert.ok(
    !failedLoadHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy["sched-open-load-fails"],
    "a failed running open must roll back the provisional busy flag it introduced"
  );

  const staleRequestHarness = createBridgeHarness();
  const targetLoad = deferred();
  staleRequestHarness.handlers.load_session = function (args) {
    if (args.id === "sched-open-stale-request") return targetLoad.promise;
    return { metadata: { id: args.id, title: "Other" }, messages: [], artifacts: [] };
  };
  await staleRequestHarness.bridge.sessions.switchToSession("chat-origin");
  const staleOpening = staleRequestHarness.bridge.scheduled.openScheduledRunChat({
    id: "run-open-stale-request",
    automationId: "automation-open-stale-request",
    sessionId: "sched-open-stale-request",
    status: "running",
  }, { name: "Stale open task" });
  await tick();
  assert.strictEqual(await staleRequestHarness.bridge.sessions.switchToSession("chat-other"), true);
  targetLoad.resolve({
    metadata: { id: "sched-open-stale-request", title: "Stale scheduled load" },
    messages: [], artifacts: [],
  });
  assert.strictEqual(await staleOpening, false);
  assert.strictEqual(staleRequestHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, "chat-other");
  assert.ok(
    !staleRequestHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy["sched-open-stale-request"],
    "an invalidated running open must roll back only its provisional busy flag"
  );

  const liveHarness = createBridgeHarness();
  await liveHarness.bridge.sessions.switchToSession("chat-origin");
  const liveRun = {
    id: "run-open-live",
    automationId: "automation-open-live",
    sessionId: "sched-open-live",
    status: "running",
  };
  assert.strictEqual(await liveHarness.bridge.scheduled.openScheduledRunChat(liveRun, { name: "Live task" }), true);
  liveHarness.emit("chat:delta", { session_id: liveRun.sessionId, text: "real live output" });
  assert.strictEqual(await liveHarness.bridge.scheduled.exitScheduledRunChat(), true);
  liveHarness.handlers.load_session = function (args) {
    if (args.id === liveRun.sessionId) throw new Error("reopen failed");
    return { metadata: { id: args.id, title: "Origin" }, messages: [], artifacts: [] };
  };
  assert.strictEqual(await liveHarness.bridge.scheduled.openScheduledRunChat(liveRun, { name: "Live task" }), false);
  assert.strictEqual(
    liveHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy[liveRun.sessionId],
    true,
    "failure rollback must not clear a busy phase that existed before this open attempt"
  );
}

async function concurrentFailedRunningOpensShareRollback() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let loadCalls = 0;
  await bridge.sessions.switchToSession("chat-origin");
  harness.handlers.load_session = function (args) {
    if (args.id === "sched-double-open-fails") {
      loadCalls += 1;
      throw new Error("double open load failed");
    }
    return { metadata: { id: args.id, title: "Origin" }, messages: [], artifacts: [] };
  };
  const run = {
    id: "run-double-open-fails",
    automationId: "automation-double-open-fails",
    sessionId: "sched-double-open-fails",
    status: "running",
  };
  const first = bridge.scheduled.openScheduledRunChat(run, { name: "Double open task" });
  const second = bridge.scheduled.openScheduledRunChat(run, { name: "Double open task" });
  const results = await Promise.all([first, second]);

  assert.deepStrictEqual(results, [false, false]);
  assert.strictEqual(loadCalls, 1, "concurrent opens for one scheduled session must share one durable load");
  assert.ok(
    !bridge.state.getMany(['sessions', 'chat', 'scheduled']).sessionBusy[run.sessionId],
    "the shared failed open must roll back provisional busy after its final caller settles"
  );
}

async function scheduledOwnerRegistryIsBoundedAndProtectsLive() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-origin");
  const liveRun = {
    id: "run-owner-live",
    automationId: "automation-owner-live",
    sessionId: "owned-owner-live",
    status: "running",
  };
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(liveRun, { name: "Owner live task" }), true);
  harness.emit("chat:delta", { session_id: liveRun.sessionId, text: "protected owner live output" });

  harness.handlers.list_scheduled_task_runs = function () {
    return Array.from({ length: 80 }, function (_, index) {
      return {
        id: "run-owner-" + index,
        automationId: "automation-owner-history",
        sessionId: "owned-owner-" + index,
        status: "completed",
        unread: true,
      };
    });
  };
  bridge.scheduled.selectScheduledTask("automation-owner-history");
  await bridge.scheduled.loadScheduledTaskRuns("automation-owner-history", 80);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, liveRun.sessionId);
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems).includes("protected owner live output"),
    "owner pruning must preserve the current live scheduled conversation"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);

  harness.emit("chat:done", { session_id: "owned-owner-79" });
  await tick();
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-owner-79",
    automationId: "automation-owner-history",
    sessionId: "owned-owner-79",
    status: "running",
  }, { name: "Pruned owner task" }), true);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    true,
    "hard cap must evict lower-priority visible owners once current/context consume registry slots"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);

  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-owner-0",
    automationId: "automation-owner-history",
    sessionId: "owned-owner-0",
    status: "running",
  }, { name: "Visible owner task" }), true);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    false,
    "the most recent visible terminal run owner must survive registry pruning"
  );

  const busyHarness = createBridgeHarness();
  await busyHarness.bridge.sessions.switchToSession("chat-origin");
  for (let busyIndex = 0; busyIndex < 70; busyIndex++) {
    assert.strictEqual(await busyHarness.bridge.scheduled.openScheduledRunChat({
      id: "run-owner-busy-" + busyIndex,
      automationId: "automation-owner-busy-" + busyIndex,
      sessionId: "owned-owner-busy-" + busyIndex,
      status: "running",
    }, { name: "Busy owner " + busyIndex }), true);
    assert.strictEqual(await busyHarness.bridge.scheduled.exitScheduledRunChat(), true);
  }
  busyHarness.emit("chat:done", { session_id: "owned-owner-busy-0" });
  await tick();
  assert.strictEqual(await busyHarness.bridge.scheduled.openScheduledRunChat({
    id: "run-owner-busy-0",
    automationId: "automation-owner-busy-0",
    sessionId: "owned-owner-busy-0",
    status: "running",
  }, { name: "Busy owner 0" }), true);
  assert.strictEqual(
    busyHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    false,
    "a live buffer must remain recognizable after its separate owner registry entry is hard-capped"
  );
}

async function scheduledBufferLruNeverEvictsLive() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  await bridge.sessions.switchToSession("chat-origin");

  harness.emit("chat:delta", {
    session_id: "sched-lru-cold",
    text: "cold buffer should be evicted",
  });
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-lru-live",
    automationId: "automation-lru-live",
    sessionId: "sched-lru-live",
    status: "running",
    unread: false,
  }, { id: "automation-lru-live", name: "LRU live task" }), true);
  harness.emit("chat:delta", {
    session_id: "sched-lru-live",
    text: "live buffer must survive",
  });
  harness.handlers.load_session = function (args) {
    if (args.id !== "sched-lru-live") {
      return { metadata: { id: args.id, title: "Other" }, messages: [], artifacts: [] };
    }
    return {
      metadata: { id: "sched-lru-live", title: "LRU live task", message_count: 2 },
      transcript_revision: "rev-lru-live",
      messages: [
        { role: "user", content: [{ type: "text", text: "原问题" }] },
        { role: "assistant", content: [{ type: "text", text: "live buffer must survive" }] },
      ],
      artifacts: [],
    };
  };
  await bridge.chat.sendMessage("queued live follow-up");
  // Busy send = steer injection: the chip shows immediately and waits for
  // engine-event settlement.
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).queued.length, 1);
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    1,
    "live follow-up during scheduled turn steers into the engine"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);

  for (let i = 0; i < 70; i++) {
    harness.emit("chat:delta", {
      session_id: "sched-lru-cold-" + i,
      text: "cold " + i,
    });
  }

  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-lru-cold",
    automationId: "automation-lru-cold",
    sessionId: "sched-lru-cold",
    status: "running",
    unread: false,
  }, { id: "automation-lru-cold", name: "LRU cold task" }), true);
  assert.ok(
    !JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems).includes("cold buffer should be evicted"),
    "an inactive scheduled buffer older than the 64-entry cap should be evicted"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);

  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-lru-live",
    automationId: "automation-lru-live",
    sessionId: "sched-lru-live",
    status: "running",
    unread: false,
  }, { id: "automation-lru-live", name: "LRU live task" }), true);
  const live = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    JSON.stringify(live.chatItems).includes("live buffer must survive"),
    "LRU must never evict a busy scheduled buffer"
  );
  // The steered chip (awaiting engine-event settlement) stays in the live
  // buffer's queue and is LRU-protected together with the buffer.
  assert.strictEqual(live.queued.length, 1, "queued steer chip survives with the protected live buffer");
  assert.strictEqual(live.queued[0].text, "queued live follow-up");
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "steer_chat"; }).length,
    1,
    "exactly one steer_chat call across the whole LRU scenario"
  );

  const saturatedHarness = createBridgeHarness();
  await saturatedHarness.bridge.sessions.switchToSession("chat-origin");
  for (let protectedIndex = 0; protectedIndex < 64; protectedIndex++) {
    assert.strictEqual(await saturatedHarness.bridge.scheduled.openScheduledRunChat({
      id: "run-protected-" + protectedIndex,
      automationId: "automation-protected-" + protectedIndex,
      sessionId: "sched-protected-" + protectedIndex,
      status: "running",
    }, { name: "Protected task " + protectedIndex }), true);
    assert.strictEqual(await saturatedHarness.bridge.scheduled.exitScheduledRunChat(), true);
  }
  assert.strictEqual(await saturatedHarness.bridge.scheduled.openScheduledRunChat({
    id: "run-protected-new",
    automationId: "automation-protected-new",
    sessionId: "sched-protected-new",
    status: "running",
  }, { name: "New protected task" }), true);
  assert.strictEqual(
    saturatedHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy,
    true,
    "when all 64 older buffers are live, LRU must retain the newly opened running buffer too"
  );
}

async function scheduledTemplateSourcePersistenceBehavior() {
  const sharedStorage = Object.create(null);
  const first = createBridgeHarness(sharedStorage);
  let backendInput = null;
  first.handlers.create_scheduled_task = function (args) {
    backendInput = args.input;
    return Object.assign({ id: "automation-template" }, args.input);
  };
  // createScheduledTask 成功后会立即重拉任务列表;真实后端此时必然已包含新任务。
  first.handlers.list_scheduled_tasks = function () {
    return backendInput ? [Object.assign({ id: "automation-template" }, backendInput)] : [];
  };
  const created = await first.bridge.scheduled.createScheduledTask({
    name: "Completely renamed",
    prompt: "Completely edited prompt",
    rrule: "FREQ=HOURLY;INTERVAL=3",
    templateId: "weekly-review",
  });
  assert.ok(!Object.prototype.hasOwnProperty.call(backendInput, "templateId"), "UI-only template ids must not leak into the base request");
  assert.strictEqual(created.templateId, "weekly-review");

  const second = createBridgeHarness(sharedStorage);
  second.handlers.list_scheduled_tasks = function () {
    return [{
      id: "automation-template",
      name: "Completely renamed",
      prompt: "Completely edited prompt",
      rrule: "FREQ=HOURLY;INTERVAL=3",
    }];
  };
  await second.bridge.scheduled.loadScheduledTasks();
  assert.strictEqual(
    second.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTasks[0].templateId,
    "weekly-review",
    "template source must survive a bridge reload even when every visible template field was customized"
  );
}

async function scheduledUnreadPollingRaceBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const task = { id: "automation-race", name: "Race task", hasUnreadRuns: true };
  const run = {
    id: "run-race", automationId: task.id, sessionId: "sched-race",
    status: "completed", unread: true,
  };
  harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
  harness.handlers.read_scheduled_task = function () { return Object.assign({}, task); };
  harness.handlers.list_scheduled_task_runs = function () { return [Object.assign({}, run)]; };
  harness.handlers.mark_scheduled_run_viewed = function () {
    return { automationId: task.id, runId: run.id, hasUnreadRuns: false };
  };
  await bridge.scheduled.loadScheduledTasks();
  bridge.scheduled.selectScheduledTask(task.id);
  await bridge.scheduled.readScheduledTask(task.id);
  await bridge.scheduled.loadScheduledTaskRuns(task.id, 20);

  const staleTasks = deferred();
  const staleDetail = deferred();
  const staleRuns = deferred();
  harness.handlers.list_scheduled_tasks = function () { return staleTasks.promise; };
  harness.handlers.read_scheduled_task = function () { return staleDetail.promise; };
  harness.handlers.list_scheduled_task_runs = function () { return staleRuns.promise; };
  const staleRefresh = bridge.scheduled.refreshScheduledTaskData(100);
  await tick();

  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(run, task), true);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRuns[0].unread, false);
  staleTasks.resolve([Object.assign({}, task)]);
  staleDetail.resolve(Object.assign({}, task));
  staleRuns.resolve([Object.assign({}, run)]);
  await staleRefresh;
  const finalState = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(finalState.scheduledTaskRuns[0].unread, false, "an older poll must not resurrect a viewed run dot");
  assert.strictEqual(finalState.scheduledTasks[0].hasUnreadRuns, false, "an older poll must not resurrect the task aggregate dot");
  assert.strictEqual(finalState.scheduledTaskDetail.hasUnreadRuns, false);
}

async function scheduledRunNavigationBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;

  assert.strictEqual(await bridge.sessions.switchToSession("chat-origin"), true);
  bridge.scheduled.selectScheduledTask("automation-1");
  await bridge.scheduled.readScheduledTask("automation-1");
  harness.handlers.list_scheduled_task_runs = function () {
    return [{ id: "run-1", automationId: "automation-1", sessionId: "sched-run-1", status: "completed" }];
  };
  await bridge.scheduled.loadScheduledTaskRuns("automation-1", 20);
  assert.strictEqual(
    await bridge.scheduled.openScheduledRunChat(
      { id: "run-1", automationId: "automation-1", sessionId: "sched-run-1", status: "completed" },
      { id: "automation-1", name: "Nightly report", model: "/locked-model", mode: "plan" }
    ),
    true
  );
  await bridge.chat.sendMessage("continue the scheduled conversation");
  const followup = harness.calls.filter(function (call) { return call.cmd === "chat"; }).pop();
  assert.strictEqual(followup.args.sessionId, "sched-run-1");
  assert.strictEqual(followup.args.restrictTools, false);
  await harness.emit("chat:done", { session_id: "sched-run-1", status: "Completed", error: null });
  const editCallsBefore = harness.calls.filter(function (call) { return call.cmd === "edit_last_turn"; }).length;
  await bridge.interaction.editLastTurn("rewrite scheduled output");
  const editCalls = harness.calls.filter(function (call) { return call.cmd === "edit_last_turn"; });
  assert.strictEqual(editCalls.length, editCallsBefore + 1);
  assert.strictEqual(editCalls[editCalls.length - 1].args.sessionId, "sched-run-1");
  const opened = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(opened.activeSessionId, "sched-run-1");
  assert.deepStrictEqual(opened.scheduledRunContext, {
    sessionId: "sched-run-1",
    returnSessionId: "chat-origin",
    automationId: "automation-1",
    runId: "run-1",
    taskName: "Nightly report",
    model: "/locked-model",
    mode: "yolo",
  });

  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  const restored = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(restored.activeSessionId, "chat-origin");
  assert.strictEqual(restored.scheduledRunContext, null);
  assert.strictEqual(restored.selectedScheduledTaskId, "automation-1");
  assert.strictEqual(restored.scheduledTaskDetail.id, "automation-1");
  assert.strictEqual(restored.scheduledTaskRuns[0].id, "run-1");

  await bridge.scheduled.openScheduledRunChat(
    { id: "run-1", automationId: "automation-1", sessionId: "sched-run-1", status: "completed" },
    { id: "automation-1", name: "Nightly report" }
  );
  await bridge.sessions.createNewSession();
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, null);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext, null);

  await bridge.sessions.switchToSession("chat-origin");
  await bridge.scheduled.openScheduledRunChat(
    { id: "run-1", automationId: "automation-1", sessionId: "sched-run-1", status: "completed" },
    { id: "automation-1", name: "Nightly report", model: "/locked-model", mode: "plan" }
  );
  await bridge.sessions.switchToSession("chat-origin");
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext, null);

  harness.handlers.load_session = function (args) {
    if (args.id === "sched-missing") throw new Error("missing scheduled session");
    return {
      metadata: { id: args.id, title: "New chat" },
      messages: [],
      artifacts: [],
    };
  };
  const chatItemsBeforeFailure = JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems);
  assert.strictEqual(
    await bridge.scheduled.openScheduledRunChat(
      { id: "run-missing", automationId: "automation-1", sessionId: "sched-missing", status: "completed" },
      { name: "Missing run" }
    ),
    false
  );
  const failedOpen = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(failedOpen.activeSessionId, "chat-origin");
  assert.strictEqual(failedOpen.scheduledRunContext, null);
  assert.ok(String(failedOpen.scheduledTaskError).includes("missing scheduled session"));
  assert.strictEqual(JSON.stringify(failedOpen.chatItems), chatItemsBeforeFailure, "scheduled load errors must not pollute chat");
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({ id: "no-session", status: "completed" }, {}), false);
  assert.ok(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskError, "missing run sessions should expose a scheduled-scoped error");
}

async function scheduledSelectionGenerationBehavior() {
  const harness = createBridgeHarness();
  const listA = deferred();
  const listB = deferred();
  let listCalls = 0;
  harness.handlers.list_scheduled_tasks = function () {
    listCalls += 1;
    return listCalls === 1 ? listA.promise : listB.promise;
  };

  harness.bridge.scheduled.selectScheduledTask("automation-a");
  const tasksA = harness.bridge.scheduled.loadScheduledTasks();
  harness.bridge.scheduled.selectScheduledTask("automation-b");
  const tasksB = harness.bridge.scheduled.loadScheduledTasks();
  listB.resolve([{ id: "automation-b", name: "B" }]);
  await tasksB;
  assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskLoading, false, "an old task-list generation must not keep the current selection loading");
  listA.resolve([{ id: "automation-a", name: "A" }]);
  await tasksA;
  let state = harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(state.selectedScheduledTaskId, "automation-b");
  assert.strictEqual(state.scheduledTasks[0].id, "automation-b", "a stale task list must not replace the current generation");

  const detailA = deferred();
  const detailB = deferred();
  const runsA = deferred();
  const runsB = deferred();
  harness.handlers.read_scheduled_task = function (args) {
    return args.id === "automation-a" ? detailA.promise : detailB.promise;
  };
  harness.handlers.list_scheduled_task_runs = function (args) {
    return args.id === "automation-a" ? runsA.promise : runsB.promise;
  };

  harness.bridge.scheduled.selectScheduledTask("automation-a");
  const readA = harness.bridge.scheduled.readScheduledTask("automation-a");
  const loadRunsA = harness.bridge.scheduled.loadScheduledTaskRuns("automation-a", 20);
  harness.bridge.scheduled.selectScheduledTask("automation-b");
  const readB = harness.bridge.scheduled.readScheduledTask("automation-b");
  const loadRunsB = harness.bridge.scheduled.loadScheduledTaskRuns("automation-b", 20);
  detailB.resolve({ id: "automation-b", name: "B detail" });
  runsB.resolve([{ id: "run-b", automationId: "automation-b" }]);
  await Promise.all([readB, loadRunsB]);
  assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskLoading, false, "old detail/run requests must not keep the current selection loading");
  detailA.resolve({ id: "automation-a", name: "A detail" });
  runsA.resolve([{ id: "run-a", automationId: "automation-a" }]);
  await Promise.all([readA, loadRunsA]);
  state = harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(state.selectedScheduledTaskId, "automation-b");
  assert.strictEqual(state.scheduledTaskDetail.id, "automation-b");
  assert.strictEqual(state.scheduledTaskRuns[0].id, "run-b");
  assert.strictEqual(state.scheduledTaskLoading, false);

  let refreshes = 0;
  let aggregateRefreshes = 0;
  harness.handlers.list_scheduled_task_runs = function () {
    refreshes += 1;
    return [{ id: "run-b2", automationId: "automation-b" }];
  };
  harness.handlers.list_scheduled_tasks = function () {
    listCalls += 1;
    return [
      { id: "automation-a", name: "A", hasUnreadRuns: true },
      { id: "automation-b", name: "B", hasUnreadRuns: false },
    ];
  };
  harness.handlers.list_scheduled_runs = function () {
    aggregateRefreshes += 1;
    return [];
  };
  harness.emit("scheduled_task:run_updated", { automationId: "automation-a" });
  harness.emit("scheduled_task:run_updated", { automationId: "automation-b" });
  await new Promise(function (resolve) { setTimeout(resolve, 450); });
  await tick();
  assert.strictEqual(listCalls, 3, "burst run events should debounce to one global task refresh");
  assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTasks[0].hasUnreadRuns, true, "the unselected task unread summary should enter global state");
  assert.strictEqual(refreshes, 1, "the selected task detail should refresh once after the event burst");
  assert.strictEqual(aggregateRefreshes, 1, "the global scheduled-run sidebar should refresh once after the event burst");
}

async function scheduledRefreshDoesNotOverlap() {
  const harness = createBridgeHarness();
  const pendingTasks = deferred();
  const pendingDetail = deferred();
  const pendingRuns = deferred();
  const counts = { tasks: 0, detail: 0, runs: 0 };
  harness.handlers.list_scheduled_tasks = function () { counts.tasks += 1; return pendingTasks.promise; };
  harness.handlers.read_scheduled_task = function () { counts.detail += 1; return pendingDetail.promise; };
  harness.handlers.list_scheduled_task_runs = function () { counts.runs += 1; return pendingRuns.promise; };
  harness.bridge.scheduled.selectScheduledTask("automation-b");

  const first = harness.bridge.scheduled.refreshScheduledTaskData(100);
  const overlapping = harness.bridge.scheduled.refreshScheduledTaskData(100);
  await tick();
  assert.deepStrictEqual(counts, { tasks: 1, detail: 1, runs: 1 }, "overlapping polls must share one refresh");
  pendingTasks.resolve([{ id: "automation-b", name: "B" }]);
  pendingDetail.resolve({ id: "automation-b", name: "B" });
  pendingRuns.resolve([{ id: "run-b", automationId: "automation-b" }]);
  await Promise.all([first, overlapping]);

  harness.handlers.list_scheduled_tasks = function () { counts.tasks += 1; return [{ id: "automation-b", name: "B2" }]; };
  harness.handlers.read_scheduled_task = function () { counts.detail += 1; return { id: "automation-b", name: "B2" }; };
  harness.handlers.list_scheduled_task_runs = function () { counts.runs += 1; return [{ id: "run-b2", automationId: "automation-b" }]; };
  await harness.bridge.scheduled.refreshScheduledTaskData(100);
  assert.deepStrictEqual(counts, { tasks: 2, detail: 2, runs: 2 }, "the next poll should run after the prior one settles");
}

async function scheduledMutationErrorBehavior() {
  const cases = [
    ["pauseScheduledTask", "pause_scheduled_task", ["automation-1"]],
    ["resumeScheduledTask", "resume_scheduled_task", ["automation-1"]],
    ["deleteScheduledTask", "delete_scheduled_task", ["automation-1"]],
    ["runScheduledTaskNow", "run_scheduled_task_now", ["automation-1"]],
    ["createScheduledTask", "create_scheduled_task", [{ name: "X", prompt: "Y", rrule: "FREQ=DAILY" }]],
  ];
  for (let i = 0; i < cases.length; i++) {
    const harness = createBridgeHarness();
    const entry = cases[i];
    harness.handlers[entry[1]] = function () { throw new Error("visible scheduled failure"); };
    await assert.rejects(function () { return harness.bridge.scheduled[entry[0]].apply(null, entry[2]); }, /visible scheduled failure/);
    const state = harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']);
    assert.ok(String(state.scheduledTaskError).includes("visible scheduled failure"), entry[0] + " should expose its error");
    assert.strictEqual(state.scheduledTaskBusyAction, null, entry[0] + " should clear busy after failure");
    harness.bridge.scheduled.dismissScheduledTaskError();
    assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskError, null, entry[0] + " errors should be dismissible");
  }

  const chatHarness = createBridgeHarness();
  chatHarness.handlers.scheduled_task_chat_prompt = function () { throw new Error("chat creation failed"); };
  await assert.rejects(function () { return chatHarness.bridge.scheduled.startScheduledTaskChat(); }, /chat creation failed/);
  assert.ok(String(chatHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskError).includes("chat creation failed"));
  assert.strictEqual(chatHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, null, "failed chat creation must not change sessions");
  assert.strictEqual(chatHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskBusyAction, null);
}

async function scheduledDeletePreservesHistoryAndSessionBuffers() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  harness.emit("chat:delta", { session_id: "sched-delete-exact", text: "retain this exact buffer" });
  harness.emit("chat:delta", { session_id: "sched-delete-retain", text: "retain this sibling buffer" });
  harness.handlers.list_scheduled_tasks = function () {
    return [{ id: "automation-delete", name: "Deleted task", model: "model-delete" }];
  };
  harness.handlers.list_scheduled_runs = function () {
    return [
      {
        id: "run-delete-exact",
        automationId: "automation-delete",
        sessionId: "sched-delete-exact",
        status: "completed",
        archived: false,
      },
      {
        id: "run-delete-retain",
        automationId: "automation-other",
        sessionId: "sched-delete-retain",
        status: "completed",
        archived: false,
        taskName: "Sibling task",
      },
    ];
  };
  harness.handlers.delete_scheduled_task = function () {
    return {
      id: "automation-delete",
    };
  };
  await bridge.scheduled.loadScheduledTasks();
  await bridge.scheduled.loadScheduledTaskRecentRuns();
  await bridge.scheduled.deleteScheduledTask("automation-delete");

  const afterDelete = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.ok(
    afterDelete.scheduledTasks.every(function (task) { return task.id !== "automation-delete"; }),
    "deleting a task must remove only its schedule definition"
  );
  assert.deepStrictEqual(
    afterDelete.scheduledTaskRecentRuns
      .map(function (run) { return run.id; })
      .sort((left, right) => left.localeCompare(right)),
    ["run-delete-exact", "run-delete-retain"],
    "deleting a task must keep both its run history and unrelated run history"
  );
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-delete-exact",
    automationId: "automation-delete",
    sessionId: "sched-delete-exact",
    status: "running",
  }, { id: "automation-delete", name: "Deleted task" }), true);
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems).includes("retain this exact buffer"),
    "deleting a task must preserve its scheduled conversation buffer"
  );
  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat({
    id: "run-delete-retain",
    automationId: "automation-other",
    sessionId: "sched-delete-retain",
    status: "running",
  }, { id: "automation-other", name: "Sibling task" }), true);
  assert.ok(
    JSON.stringify(bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems).includes("retain this sibling buffer"),
    "deleting one task must not guess at or purge unreported scheduled session ids"
  );

  const restartHarness = createBridgeHarness();
  restartHarness.handlers.list_scheduled_tasks = function () {
    return [];
  };
  restartHarness.handlers.list_scheduled_runs = function () {
    return [{
      id: "run-archived",
      automationId: "automation-archived",
      sessionId: "sched-archived",
      status: "completed",
      archived: false,
      taskName: "Archived task",
      taskModel: "archived-model",
    }];
  };
  restartHarness.emit("chat:delta", {
    session_id: "sched-archived",
    text: "retained after restart",
  });
  await restartHarness.bridge.scheduled.loadScheduledTasks();
  await restartHarness.bridge.scheduled.loadScheduledTaskRecentRuns();
  const archivedRows = restartHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns;
  assert.strictEqual(
    archivedRows[0].taskName,
    "Archived task",
    "an archived run must retain its task-name snapshot after restart"
  );
  assert.strictEqual(await restartHarness.bridge.scheduled.openScheduledRunChat(
    archivedRows[0],
    null
  ), true);
  assert.strictEqual(
    restartHarness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext.model,
    "archived-model",
    "an archived run must retain its task-model snapshot after restart"
  );
}

async function scheduledRecentRunsIgnoreStaleAggregate() {
  const harness = createBridgeHarness();
  const staleRuns = deferred();
  harness.handlers.list_scheduled_tasks = function () {
    return [{ id: "automation-stale", name: "Stale task" }];
  };
  harness.handlers.list_scheduled_runs = function () { return staleRuns.promise; };
  harness.handlers.delete_scheduled_task = function () {
    return { id: "automation-stale" };
  };
  await harness.bridge.scheduled.loadScheduledTasks();
  const loading = harness.bridge.scheduled.loadScheduledTaskRecentRuns();
  await tick();
  await harness.bridge.scheduled.deleteScheduledTask("automation-stale");
  staleRuns.resolve([{
    id: "run-stale",
    automationId: "automation-stale",
    sessionId: "sched-stale",
    status: "completed",
    archived: false,
  }]);
  await loading;
  assert.strictEqual(
    harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.length,
    0,
    "an older aggregate response must not overwrite the post-delete history snapshot"
  );
}

async function scheduledRunRecordSessionActionsBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const sessionId = "sched-run-record-actions";
  let sessionTitle = "每天给我推送时尚新闻";
  let pinned = false;
  let pinnedAt = null;
  const task = {
    id: "automation-record",
    name: "Fashion brief",
    prompt: "Run",
    rrule: "FREQ=HOURLY;INTERVAL=1",
  };
  let archivedIds = [];
  harness.handlers.list_sessions = function () { return []; };
  harness.handlers.list_archived_sessions = function () {
    return archivedIds.map(function (id) {
      return { id, title: sessionTitle, archived_at: "2026-07-15T11:00:00Z" };
    });
  };
  harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
  function listRecordRuns() {
    return [{
      id: "run-record",
      automationId: task.id,
      sessionId,
      sessionTitle,
      status: "completed",
      unread: true,
      pinned,
      pinnedAt,
      archived: archivedIds.includes(sessionId),
    }];
  }
  harness.handlers.list_scheduled_task_runs = listRecordRuns;
  harness.handlers.list_scheduled_runs = listRecordRuns;
  // 定时运行会话与普通会话共用同一批 session 命令(后端按 SessionKind 分发)。
  harness.handlers.rename_session = function (args) {
    assert.strictEqual(args.id, sessionId);
    sessionTitle = args.title;
    return null;
  };
  harness.handlers.set_session_pinned = function (args) {
    assert.strictEqual(args.id, sessionId);
    pinned = !!args.pinned;
    pinnedAt = args.pinned ? "2026-07-15T10:00:00Z" : null;
    return null;
  };
  harness.handlers.set_session_archived = function (args) {
    assert.strictEqual(args.id, sessionId);
    if (args.archived) archivedIds.push(args.id);
    else archivedIds = archivedIds.filter(function (id) { return id !== args.id; });
    return null;
  };
  harness.handlers.delete_session = function (args) {
    assert.strictEqual(args.id, sessionId);
    return null;
  };

  await bridge.lifecycle.init();
  await bridge.scheduled.loadScheduledTasks();
  await bridge.scheduled.loadScheduledTaskRecentRuns();

  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0].sessionId, sessionId);
  await bridge.sessions.renameSession(sessionId, "重命名后的定时任务记录");
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0].sessionTitle, "重命名后的定时任务记录");
  assert.strictEqual(
    harness.calls.some(function (call) {
      return call.cmd === "rename_session" && call.args.id === sessionId;
    }),
    true,
    "renaming a scheduled run record should rename the backing session"
  );

  await bridge.sessions.toggleSessionPinned(sessionId, true);
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0].pinned, true);
  assert.strictEqual(
    harness.calls.some(function (call) {
      return call.cmd === "set_session_pinned" && call.args.id === sessionId && call.args.pinned === true;
    }),
    true,
    "pinning a scheduled run record should pin the backing session"
  );

  await bridge.sessions.archiveSession(sessionId);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (run) { return run.sessionId === sessionId; }),
    false,
    "archiving a scheduled run record should remove it from the sidebar shortcut list"
  );
  assert.strictEqual(
    harness.calls.some(function (call) {
      return call.cmd === "set_session_archived" && call.args.id === sessionId && call.args.archived === true;
    }),
    true,
    "archiving a scheduled run record should archive the backing session"
  );
  // 归档后的运行不再回流侧边栏(archived 由后端 run DTO 携带)。
  await bridge.scheduled.loadScheduledTaskRecentRuns();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (run) { return run.sessionId === sessionId; }),
    false,
    "archived scheduled runs must stay out of the sidebar list after a reload"
  );
  await bridge.sessions.restoreArchivedSession(sessionId);

  await bridge.scheduled.loadScheduledTaskRecentRuns();
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0].sessionId, sessionId);
  await bridge.sessions.deleteSession(sessionId);
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (run) { return run.sessionId === sessionId; }),
    false,
    "deleting a scheduled run record should remove it from the sidebar shortcut list"
  );
  assert.strictEqual(
    harness.calls.some(function (call) {
      return call.cmd === "delete_session" && call.args.id === sessionId;
    }),
    true,
    "deleting a scheduled run record goes through delete_session (backend dispatches by SessionKind)"
  );
  assert.strictEqual(harness.calls.some(function (call) { return call.cmd === "delete_scheduled_task"; }), false);
}

async function scheduledSessionPersistenceBehavior() {
  const harness = createBridgeHarness();
  const sessionId = "owned-run-session-1";
  await harness.bridge.scheduled.openScheduledRunChat(
    { id: "run-1", automationId: "automation-1", sessionId, status: "running" },
    { name: "Nightly report" }
  );
  await harness.bridge.scheduled.exitScheduledRunChat();
  harness.calls.length = 0;
  assert.strictEqual(await harness.bridge.sessions.switchToSession(sessionId), true);

  await harness.bridge.sessions.renameSession(sessionId, "用户重命名的定时任务记录");
  await harness.bridge.chat.cancelGeneration();
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();
  const scheduledCalls = harness.calls.filter(function (call) {
    return call.args && (call.args.id === sessionId || call.args.sessionId === sessionId);
  });
  assert.ok(
    !scheduledCalls.some(function (call) { return call.cmd === "save_session_artifacts"; }),
    "scheduled chat completion and stop must never replace backend-owned artifact paths"
  );
  assert.ok(
    scheduledCalls.some(function (call) { return call.cmd === "rename_session"; }),
    "scheduled run record titles may be user-renamed through the sidebar session action"
  );
  assert.ok(
    !scheduledCalls.some(function (call) { return call.cmd === "list_workspace_files"; }),
    "scheduled sessions must not run the ordinary frontend artifact reconciliation path"
  );
}

async function scheduledDraftModelBehavior() {
  const harness = createBridgeHarness();
  let capturedInput = null;
  let rejectCreate = true;
  harness.handlers.create_scheduled_task = function (args) {
    if (rejectCreate) throw new Error("cannot create scheduled draft");
    capturedInput = args.input;
    return Object.assign({ id: "automation-created" }, args.input);
  };
  await harness.bridge.lifecycle.init();
  await harness.bridge.scheduled.startScheduledTaskChat();
  await harness.bridge.chat.sendMessage("Create a report schedule");
  let sessionId = harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId;
  harness.emit("chat:delta", {
    session_id: sessionId,
    text: "```scheduled-task-draft\n{\"name\":\"Report\",\"prompt\":\"Run report\",\"rrule\":\"FREQ=DAILY\"}\n```",
  });
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();
  assert.ok(String(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskError).includes("cannot create scheduled draft"));
  assert.ok(
    harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).chatItems.some(function (item) {
      return item.type === "system" && String(item.text || "").includes("cannot create scheduled draft");
    }),
    "automatic creation failures must remain visible in the creation chat"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "create_scheduled_task"; }).length,
    1,
    "a valid chat-generated definition should attempt creation immediately"
  );

  rejectCreate = false;
  await harness.bridge.scheduled.startScheduledTaskChat();
  await harness.bridge.chat.sendMessage("Create the edited report schedule");
  sessionId = harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId;
  harness.emit("chat:delta", {
    session_id: sessionId,
    text: "```scheduled-task-draft\n{\"name\":\"Edited report\",\"prompt\":\"Run the edited report\",\"rrule\":\"FREQ=DAILY\",\"cwds\":[\"D:/workspace\"],\"mode\":\"plan\",\"allowShell\":true}\n```",
  });
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();
  assert.ok(capturedInput, "valid chat-generated parameters should call create_scheduled_task automatically");
  assert.strictEqual(capturedInput.name, "Edited report");
  assert.strictEqual(capturedInput.prompt, "Run the edited report");
  assert.ok(!Object.prototype.hasOwnProperty.call(capturedInput, "cwds"), "the draft flow no longer sends a workspace");
  assert.strictEqual(capturedInput.mode, "yolo");
  assert.ok(!Object.prototype.hasOwnProperty.call(capturedInput, "allowShell"), "the draft flow no longer sends permission settings");
  assert.strictEqual(capturedInput.model, "/wire-active");
  assert.strictEqual(capturedInput.modelId, "model-active");
  assert.ok(!Object.prototype.hasOwnProperty.call(capturedInput, "sourceSessionId"));
  assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).selectedScheduledTaskId, "automation-created");
  assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskAutoOpenId, "automation-created");
}

async function completedRunReopenPreservesStreamingFollowup() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let scheduledSessionLoads = 0;
  const run = {
    id: "run-streaming-followup",
    automationId: "automation-streaming-followup",
    sessionId: "sched-streaming-followup",
    status: "completed",
    unread: false,
  };
  harness.handlers.load_session = function (args) {
    if (args.id === run.sessionId) scheduledSessionLoads += 1;
    const messages = [
      { role: "user", content: [{ type: "text", text: "durable scheduled prompt" }] },
      { role: "assistant", content: [{ type: "text", text: "durable scheduled answer" }] },
    ];
    if (args.id === run.sessionId && scheduledSessionLoads > 1) {
      messages.push({
        role: "user",
        content: [
          { type: "text", text: "<system-reminder>internal scheduled context</system-reminder>\ncontinue this completed run" },
          { type: "text", text: "<turn_meta>persisted metadata</turn_meta>" },
        ],
      });
    }
    return {
      metadata: { id: args.id, title: "Completed scheduled run" },
      messages,
      artifacts: [],
    };
  };

  await bridge.sessions.switchToSession("chat-origin");
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(run, {
    id: run.automationId,
    name: "Streaming follow-up task",
  }), true);
  await bridge.chat.sendMessage("continue this completed run");
  harness.emit("chat:delta", {
    session_id: run.sessionId,
    text: "partial follow-up output",
  });
  assert.strictEqual(bridge.state.getMany(['sessions', 'chat', 'scheduled']).busy, true);

  assert.strictEqual(await bridge.scheduled.exitScheduledRunChat(), true);
  assert.strictEqual(await bridge.scheduled.openScheduledRunChat(run, {
    id: run.automationId,
    name: "Streaming follow-up task",
  }), true);
  const reopened = bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(
    scheduledSessionLoads,
    1,
    "reopening an active follow-up should reuse its hydrated live buffer without loading disk again"
  );
  assert.strictEqual(reopened.busy, true, "reopening must preserve the live follow-up busy state");
  assert.ok(
    JSON.stringify(reopened.chatItems).includes("partial follow-up output"),
    "reopening must preserve partial output instead of replacing the live buffer"
  );
  assert.ok(
    JSON.stringify(reopened.chatItems).includes("durable scheduled prompt"),
    "reopening should still hydrate the durable transcript around the live buffer"
  );
  assert.strictEqual(
    reopened.chatItems.filter(function (item) {
      return item.type === "user" && item.text === "continue this completed run";
    }).length,
    1,
    "reopening must not duplicate a persisted follow-up that is still in the live buffer"
  );
}

// Round-6 M-1 (PR#629): the completed-run row's delivered sentence is
// composed exactly ONCE — the view passes the DTO's bare deliveredTarget
// id to the locale copy fn. The round-5 shape pre-composed English in the
// backend summary and the panel composed again ("delivered to session
// delivered to session X", backend English in zh/ja).
async function scheduledDeliveredTargetCompositionBehavior() {
  const viewSource = fs.readFileSync(
    path.join(__dirname, '..', 'src', 'features', 'scheduled', 'scheduled-message-display.jsx'),
    'utf8',
  );
  // Round-7 M-C: count RAW occurrences, not /deliveredTo\([^)]*\)/ matches —
  // the regex cannot cross the nested ')', so the round-6 form survived
  // exactly the doubling bug it cited (deliveredTo(delve…(x)) collapsed to
  // one match). The nested replay produces two raw occurrences.
  const occurrences = viewSource.split('deliveredTo(').length - 1;
  assert.strictEqual(occurrences, 1, 'exactly one deliveredTo composition site');
  assert.ok(
    viewSource.includes('copy.deliveredTo(item.deliveredTarget)'),
    'the view passes the DTO field bare (single, unnested call)',
  );
  for (const locale of ['en', 'zh', 'ja']) {
    const dict = fs.readFileSync(
      path.join(__dirname, '..', 'src', 'shared', 'i18n', locale + '.js'),
      'utf8',
    );
    const match = dict.match(/deliveredTo:id=>`([^`]*)`/);
    assert.ok(match, locale + ' has a deliveredTo template');
    assert.ok(
      match[1].includes('${id}'),
      locale + ' composes the sentence around the bare id',
    );
    if (locale !== 'en') {
      assert.ok(
        !match[1].includes('delivered to session'),
        locale + ' does not stack the backend English sentence',
      );
    }
  }
}

async function scheduledTaskWriteSanitizationBehavior() {
  const harness = createBridgeHarness();
  let createInput = null;
  let updateInput = null;
  harness.handlers.create_scheduled_task = function (args) {
    createInput = args.input;
    return Object.assign({ id: "automation-sanitized" }, args.input);
  };
  harness.handlers.update_scheduled_task = function (args) {
    updateInput = args.input;
    return Object.assign({ id: args.id }, args.input);
  };

  await harness.bridge.scheduled.createScheduledTask({
    name: "Sanitized task",
    prompt: "Run safely",
    rrule: "FREQ=DAILY",
    model: "/wire-active",
    modelId: "model-active",
    paused: false,
    mode: "plan",
    cwds: ["D:/external"],
    allowShell: false,
    trustMode: false,
    autoApprove: false,
    unexpected: "drop-me",
  });
  assert.strictEqual(JSON.stringify(createInput), JSON.stringify({
    mode: "yolo",
    name: "Sanitized task",
    prompt: "Run safely",
    rrule: "FREQ=DAILY",
    model: "/wire-active",
    modelId: "model-active",
    paused: false,
  }), "create must strip legacy permission, directory, and unknown fields");

  await harness.bridge.scheduled.updateScheduledTask("automation-sanitized", {
    prompt: "Run safely again",
    model: "/wire-active-2",
    modelId: "model-second",
    mode: "agent",
    cwds: ["D:/external-2"],
    allowShell: true,
    trustMode: true,
    autoApprove: true,
  });
  assert.strictEqual(JSON.stringify(updateInput), JSON.stringify({
    mode: "yolo",
    prompt: "Run safely again",
    model: "/wire-active-2",
    modelId: "model-second",
  }), "update must force Yolo and strip legacy permission or directory fields");
}

// 修复1:立即运行返回时 run 还没有 sessionId。bridge 只轮询该任务的运行列表,
// 匹配到 sessionId 后把记录并入侧边栏并停止轮询。
async function scheduledRunNowSidebarLinkBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const task = { id: "automation-poll", name: "Poll task" };
  let linked = false;
  harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
  harness.handlers.run_scheduled_task_now = function (args) {
    assert.strictEqual(args.id, task.id);
    return {
      id: "run-now-1",
      automationId: task.id,
      sessionId: null,
      status: "queued",
      scheduledFor: "2026-07-15T08:00:00Z",
      createdAt: "2026-07-15T08:00:00Z",
    };
  };
  harness.handlers.list_scheduled_task_runs = function (args) {
    assert.strictEqual(args.id, task.id, "run-now polling must only query the task that was run");
    return [{
      id: "run-now-1",
      automationId: task.id,
      sessionId: linked ? "sched-run-now-1" : null,
      status: linked ? "running" : "queued",
      scheduledFor: "2026-07-15T08:00:00Z",
      createdAt: "2026-07-15T08:00:00Z",
    }];
  };
  await bridge.scheduled.loadScheduledTasks();
  await bridge.scheduled.runScheduledTaskNow(task.id);
  await tick();
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (run) { return run && run.id === "run-now-1"; }),
    false,
    "a run without a sessionId must not enter the sidebar list"
  );
  linked = true;
  await new Promise(function (resolve) { setTimeout(resolve, 1300); });
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0] && bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns[0].sessionId,
    "sched-run-now-1",
    "once the run links its session it must appear in the sidebar list"
  );
  const pollsAfterLink = harness.calls.filter(function (call) { return call.cmd === "list_scheduled_task_runs"; }).length;
  await new Promise(function (resolve) { setTimeout(resolve, 1300); });
  assert.strictEqual(
    harness.calls.filter(function (call) { return call.cmd === "list_scheduled_task_runs"; }).length,
    pollsAfterLink,
    "polling must stop once the run has a sessionId"
  );
}

// 修复2:侧边栏聚合所有任务的所有现存运行(不再有 8 条总量 / 12 任务 / 每任务 3 条截断)。
async function scheduledRecentRunsShowAllBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const tasks = [];
  for (let index = 1; index <= 14; index++) tasks.push({ id: "auto-" + index, name: "任务" + index });
  harness.handlers.list_scheduled_tasks = function () {
    return tasks.map(function (task) { return Object.assign({}, task); });
  };
  harness.handlers.list_scheduled_runs = function () {
    const runs = [];
    tasks.forEach(function (task, taskIndex) {
      for (let i = 1; i <= 4; i++) {
        runs.push({
          id: task.id + "-run-" + i,
          automationId: task.id,
          sessionId: "sched-" + task.id + "-" + i,
          status: "completed",
          unread: false,
          archived: false,
          scheduledFor: "2026-07-" + String(taskIndex + 1).padStart(2, "0") + "T0" + i + ":00:00Z",
          createdAt: "2026-07-" + String(taskIndex + 1).padStart(2, "0") + "T0" + i + ":00:00Z",
        });
      }
    });
    return runs;
  };
  await bridge.scheduled.loadScheduledTasks();
  const rows = await bridge.scheduled.loadScheduledTaskRecentRuns();
  assert.strictEqual(rows.length, 14 * 4, "every existing run conversation must be listed");
  for (let check = 1; check < rows.length; check++) {
    assert.ok(
      new Date(rows[check - 1].scheduledFor).getTime() >= new Date(rows[check].scheduledFor).getTime(),
      "sidebar runs must be sorted by time, newest first"
    );
  }
  assert.ok(
    rows.some(function (run) { return run.automationId === "auto-14"; }),
    "tasks beyond the old 12-task window must be included"
  );
  assert.ok(
    rows.filter(function (run) { return run.automationId === "auto-1"; }).length === 4,
    "runs beyond the old 3-per-task window must be included"
  );
}

// 修复4:聊天/页面创建任务必须等 create_scheduled_task 返回真实 ID 才算成功,
// 且创建成功后立即重拉任务列表,旧的在途 list 响应不能覆盖新任务。
async function scheduledCreateListRefreshBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let created = null;
  let staleResolve = null;
  let listCalls = 0;
  harness.handlers.list_scheduled_tasks = function () {
    listCalls += 1;
    if (listCalls === 1) return new Promise(function (resolve) { staleResolve = resolve; });
    return created ? [Object.assign({}, created)] : [];
  };
  harness.handlers.create_scheduled_task = function (args) {
    created = Object.assign({ id: "automation-fresh" }, args.input || {});
    return Object.assign({}, created);
  };

  const stale = bridge.scheduled.loadScheduledTasks();
  const createdTask = await bridge.scheduled.createScheduledTask({
    name: "新任务",
    prompt: "run",
    rrule: "FREQ=HOURLY;INTERVAL=1",
  });
  assert.strictEqual(createdTask.id, "automation-fresh");
  assert.ok(listCalls >= 2, "creation must refresh the task list immediately");
  staleResolve([]);
  await stale;
  assert.ok(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTasks.some(function (task) { return task.id === "automation-fresh"; }),
    "a stale in-flight task list response must not clobber the newly created task"
  );

  // 后端没有返回真实 ID 时不能算创建成功。
  harness.handlers.create_scheduled_task = function () { return null; };
  let threw = false;
  try {
    await bridge.scheduled.createScheduledTask({ name: "坏任务", prompt: "run", rrule: "FREQ=HOURLY;INTERVAL=1" });
  } catch (error) {
    threw = true;
    assert.ok(String(error && error.message || error).includes("任务 ID"));
  }
  assert.strictEqual(threw, true, "a create response without a real id must be treated as a failure");
  assert.ok(
    !bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTasks.some(function (task) { return task.id === undefined || task.id === null; }),
    "failed creations must not leave phantom tasks in the list"
  );
}

// 删除/收纳正在查看的那次定时运行,必须退出该会话视图。
// main.jsx 只按 scheduledRunContext 的真值决定渲染 ChatView 还是 ScheduledTasksView,
// 而 ChatView 内部还要求 sessionId===activeSessionId 才渲染返回按钮 —— 只清
// activeSessionId 会卡在「定时路由下的空白页且没有返回按钮」。
async function scheduledRunViewExitBehavior() {
  const task = { id: "automation-exit", name: "Exit task" };
  const run = {
    id: "run-exit",
    automationId: task.id,
    sessionId: "sched-exit-1",
    sessionTitle: "要被处理掉的运行",
    status: "completed",
    unread: false,
    archived: false,
  };

  async function openedHarness() {
    const harness = createBridgeHarness();
    harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
    harness.handlers.list_scheduled_task_runs = function () { return [Object.assign({}, run)]; };
    harness.handlers.list_scheduled_runs = function () { return [Object.assign({}, run)]; };
    harness.handlers.list_sessions = function () { return []; };
    await harness.bridge.scheduled.loadScheduledTasks();
    await harness.bridge.scheduled.loadScheduledTaskRecentRuns();
    assert.strictEqual(await harness.bridge.scheduled.openScheduledRunChat(run, task), true);
    assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext.sessionId, run.sessionId);
    assert.strictEqual(harness.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, run.sessionId);
    return harness;
  }

  const deleting = await openedHarness();
  await deleting.bridge.sessions.deleteSession(run.sessionId);
  assert.strictEqual(
    deleting.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext,
    null,
    "删除正在查看的定时运行后必须清掉 scheduledRunContext,否则界面回不到定时任务列表"
  );
  assert.strictEqual(deleting.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, null);

  const archiving = await openedHarness();
  await archiving.bridge.sessions.archiveSession(run.sessionId);
  assert.strictEqual(
    archiving.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledRunContext,
    null,
    "收纳正在查看的定时运行后同样必须退出视图(与普通对话收纳一致)"
  );
  assert.strictEqual(archiving.bridge.state.getMany(['sessions', 'chat', 'scheduled']).activeSessionId, null);
  assert.strictEqual(
    archiving.bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (item) {
      return item && item.sessionId === run.sessionId;
    }),
    false,
    "收纳后记录应离开侧边栏"
  );

  // 收纳失败要把视图和侧边栏一起回滚,不能留下「active 有值但 context 空」的错位态。
  const failing = await openedHarness();
  failing.handlers.set_session_archived = function () { throw new Error("archive failed"); };
  await failing.bridge.sessions.archiveSession(run.sessionId);
  const rolledBack = failing.bridge.state.getMany(['sessions', 'chat', 'scheduled']);
  assert.strictEqual(rolledBack.activeSessionId, run.sessionId, "收纳失败必须回到原会话");
  assert.ok(rolledBack.scheduledRunContext, "收纳失败必须恢复定时运行上下文");
  assert.strictEqual(rolledBack.scheduledRunContext.sessionId, run.sessionId);
  assert.strictEqual(
    rolledBack.scheduledTaskRecentRuns.some(function (item) {
      return item && item.sessionId === run.sessionId;
    }),
    true,
    "收纳失败必须把记录放回侧边栏"
  );
}

// 立即运行后的轮询按 run 自身状态收工,不用固定次数:worker_count=1 时排队几分钟是常态。
async function scheduledRunNowPollStopsOnTerminalBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const task = { id: "automation-terminal", name: "Terminal task" };
  let status = "queued";
  harness.handlers.list_scheduled_tasks = function () { return [Object.assign({}, task)]; };
  harness.handlers.run_scheduled_task_now = function () {
    return { id: "run-terminal", automationId: task.id, sessionId: null, status: "queued" };
  };
  harness.handlers.list_scheduled_task_runs = function () {
    // 会话始终没建起来(例如 create_session 失败),run 最终失败收场。
    return [{ id: "run-terminal", automationId: task.id, sessionId: null, status }];
  };
  await bridge.scheduled.loadScheduledTasks();
  await bridge.scheduled.runScheduledTaskNow(task.id);
  await new Promise(function (resolve) { setTimeout(resolve, 1300); });
  const pollsWhileQueued = harness.calls.filter(function (c) { return c.cmd === "list_scheduled_task_runs"; }).length;
  assert.ok(pollsWhileQueued >= 2, "queued 且无会话时应继续轮询");

  status = "failed";
  await new Promise(function (resolve) { setTimeout(resolve, 1300); });
  const pollsAtTerminal = harness.calls.filter(function (c) { return c.cmd === "list_scheduled_task_runs"; }).length;
  await new Promise(function (resolve) { setTimeout(resolve, 1300); });
  assert.strictEqual(
    harness.calls.filter(function (c) { return c.cmd === "list_scheduled_task_runs"; }).length,
    pollsAtTerminal,
    "run 进入终态且仍无会话时必须停止轮询(再等也不会有会话)"
  );
  assert.strictEqual(
    bridge.state.getMany(['sessions', 'chat', 'scheduled']).scheduledTaskRecentRuns.some(function (item) { return item && item.id === "run-terminal"; }),
    false,
    "没有会话的运行不进侧边栏"
  );
}

async function presentationReconciliationUsesStableEventIdentity(bridgeKind) {
  const harness = createBridgeHarness(null, { bridgeKind });
  const bridge = harness.bridge;
  const sessionId = "chat-presentation-identity";
  let durable = {
    metadata: { id: sessionId, title: "Presentation identity", message_count: 0 },
    messages: [], artifacts: [], transcript_revision: "rev-0",
  };
  harness.handlers.load_session = function () { return durable; };
  harness.handlers.chat = function () { return true; };

  await bridge.sessions.switchToSession(sessionId);
  await bridge.chat.sendMessage("写一个贪吃蛇游戏");

  const writePayload = {
    session_id: sessionId,
    id: "tool-write-snake",
    name: "write",
    args: { path: "snake-game.html", content: "<!doctype html>" },
  };
  harness.emit("chat:tool_start", writePayload);
  harness.emit("chat:tool_start", writePayload);
  assert.strictEqual(
    bridge.state.get('chat').chatItems.filter(function (item) {
      return item.type === "tool" && item.toolId === writePayload.id;
    }).length,
    1,
    "a replayed tool_start must not create a second tool card"
  );

  const absoluteArtifactPath = "C:\\Users\\tester\\.pinvou3\\sessions\\" + sessionId +
    "\\workspace\\snake-game.html";
  harness.emit("artifact:disk", {
    session_id: sessionId,
    path: absoluteArtifactPath,
    event: "created",
  });
  harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: writePayload.id,
    success: true,
    output: "Wrote snake-game.html",
  });
  harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: writePayload.id,
    success: true,
    output: "Wrote snake-game.html",
  });
  assert.strictEqual(
    bridge.state.get('chat').messages.filter(function (message) {
      return (message.content || []).some(function (block) {
        return block.type === "tool_result" && block.tool_use_id === writePayload.id;
      });
    }).length,
    1,
    "a replayed tool_end must not persist a second tool result"
  );

  harness.emit("chat:delta", { session_id: sessionId, text: "游戏已经写好。" });
  durable = {
    metadata: { id: sessionId, title: "Presentation identity", message_count: 4 },
    messages: [
      { role: "user", content: [{ type: "text", text: "写一个贪吃蛇游戏" }] },
      { role: "assistant", content: [{
        type: "tool_use", id: writePayload.id, name: "write", input: writePayload.args,
      }] },
      { role: "user", content: [{
        type: "tool_result", tool_use_id: writePayload.id, content: "Wrote snake-game.html",
      }] },
      { role: "assistant", content: [{ type: "text", text: "游戏已经写好。" }] },
    ],
    artifacts: ["snake-game.html"],
    transcript_revision: "rev-1",
  };
  harness.emit("chat:done", { session_id: sessionId });
  await tick();
  await tick();

  const reconciled = bridge.state.get('chat');
  const artifactCards = reconciled.chatItems.filter(function (item) {
    return item.type === "artifact_card" && /snake-game\.html$/.test(item.path || "");
  });
  assert.strictEqual(artifactCards.length, 1,
    "relative durable and absolute live artifact paths must reconcile to one card");
  assert.strictEqual(artifactCards[0].path, absoluteArtifactPath,
    "the reconciled artifact card should keep the absolute openable path");
  assert.strictEqual(
    reconciled.artifacts.filter(function (item) { return item.basename === "snake-game.html"; }).length,
    1,
    "the artifact panel must use the same semantic identity as chat cards"
  );

  function presentArtifact(id, artifactPath, title, resolvedPath) {
    const result = { ok: true };
    const outputPath = resolvedPath === undefined ? artifactPath : resolvedPath;
    if (outputPath) result.abs_path = outputPath;
    const payload = {
      session_id: sessionId,
      id,
      name: "present_artifact",
      args: { path: artifactPath, title, description: title + " description" },
    };
    harness.emit("chat:tool_start", payload);
    harness.emit("chat:tool_end", {
      session_id: sessionId,
      id,
      success: true,
      output: JSON.stringify(result),
    });
  }

  const reportPath = "C:\\Users\\tester\\.pinvou3\\sessions\\" + sessionId +
    "\\workspace\\report.md";
  const summaryPath = "C:\\Users\\tester\\.pinvou3\\sessions\\" + sessionId +
    "\\workspace\\summary.pptx";
  presentArtifact("tool-present-report", reportPath, "Report");
  presentArtifact("tool-present-summary", summaryPath, "Summary");

  const threeCardState = bridge.state.get("chat");
  const threeCards = threeCardState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(threeCards.length, 3, "the setup must contain exactly three artifact cards");
  const originalSnakeCard = threeCards.find(function (item) {
    return /snake-game\.html$/.test(item.path || "");
  });
  const originalSnakeIndex = threeCardState.chatItems.findIndex(function (item) {
    return item.id === originalSnakeCard.id;
  });

  const editPayload = {
    session_id: sessionId,
    id: "tool-edit-snake",
    name: "edit",
    args: { path: "snake-game.html", old_string: "v1", new_string: "v2" },
  };
  harness.emit("chat:tool_start", editPayload);
  harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: editPayload.id,
    success: true,
    output: "Updated snake-game.html",
  });
  const presentationEventsBeforeUpdate = harness.getWindowEvents("pinvou:present-artifact").length;
  presentArtifact("tool-present-snake-update", "snake-game.html", "Snake game v2", null);

  const updatedCardState = bridge.state.get("chat");
  const updatedCards = updatedCardState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  const updatedSnakeCards = updatedCards.filter(function (item) {
    return /snake-game\.html$/.test(item.path || "");
  });
  assert.strictEqual(updatedCards.length, 3,
    "updating one of three artifact cards must not create a fourth card");
  assert.strictEqual(updatedSnakeCards.length, 1,
    "the updated artifact must still have exactly one card");
  assert.strictEqual(updatedSnakeCards[0].id, originalSnakeCard.id,
    "the updated artifact must preserve its card id");
  assert.strictEqual(updatedCardState.chatItems.findIndex(function (item) {
    return item.id === originalSnakeCard.id;
  }), originalSnakeIndex, "the updated artifact must preserve its card position");
  assert.strictEqual(updatedSnakeCards[0].title, "Snake game v2",
    "the existing card must receive the latest presentation metadata");
  assert.strictEqual(updatedSnakeCards[0].path, absoluteArtifactPath,
    "a relative presentation update must preserve the existing absolute openable path");
  const presentationEventsAfterUpdate = harness.getWindowEvents("pinvou:present-artifact");
  assert.strictEqual(presentationEventsAfterUpdate.length, presentationEventsBeforeUpdate + 1,
    bridgeKind + " must emit a presentation request even when artifact count stays unchanged");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(presentationEventsAfterUpdate[presentationEventsAfterUpdate.length - 1].detail)),
    {
      sessionId,
      path: absoluteArtifactPath,
      toolCallId: "tool-present-snake-update",
    },
    bridgeKind + " must present the reconciled absolute card path",
  );

  // A same-named artifact from another absolute directory gets its own card.
  const exportSummaryPath = "C:\\Users\\tester\\exports\\summary.pptx";
  presentArtifact("tool-present-summary-export", exportSummaryPath, "Summary export");
  const exportCardState = bridge.state.get("chat");
  const exportCards = exportCardState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(exportCards.length, 4,
    "a same-named artifact in another directory must append its own card");
  const summaryCards = exportCards.filter(function (item) {
    return /summary\.pptx$/.test(item.path || "");
  });
  assert.strictEqual(summaryCards.length, 2,
    "both same-named files must keep their own cards");
  assert.strictEqual(exportCards[exportCards.length - 1].path, exportSummaryPath,
    "the appended card must point at the newly presented file");
  const originalSummaryCard = summaryCards.find(function (item) { return item.path !== exportSummaryPath; });
  assert.strictEqual(originalSummaryCard.path, summaryPath,
    "the original card must keep its own openable path");

  presentArtifact("tool-present-summary-original-update", summaryPath, "Summary revised");
  const exactUpdateState = bridge.state.get("chat");
  const exactUpdateCards = exactUpdateState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(exactUpdateCards.length, 4,
    bridgeKind + " must update an older exact-path card without appending a duplicate");
  assert.strictEqual(exactUpdateCards.find(function (item) {
    return item.path === summaryPath;
  }).title, "Summary revised",
    bridgeKind + " must update the older card selected by its exact path");
  assert.strictEqual(exactUpdateCards.find(function (item) {
    return item.path === exportSummaryPath;
  }).title, "Summary export",
    bridgeKind + " must leave the newer same-named card unchanged");

  await bridge.chat.sendMessage("Update the original summary");
  const editOriginalSummary = {
    session_id: sessionId,
    id: "tool-edit-summary-original",
    name: "edit",
    args: { path: summaryPath, old_string: "v1", new_string: "v2" },
  };
  harness.emit("chat:tool_start", editOriginalSummary);
  harness.emit("chat:tool_end", {
    session_id: sessionId,
    id: editOriginalSummary.id,
    success: true,
    output: "Updated original summary",
  });
  await harness.emit("chat:done", { session_id: sessionId, status: "Completed" });
  await tick();
  await tick();
  const fallbackUpdateCards = bridge.state.get("chat").chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(fallbackUpdateCards.length, 4,
    bridgeKind + " chat:done fallback must update the older exact card without appending");
  assert.strictEqual(fallbackUpdateCards.find(function (item) {
    return item.path === summaryPath;
  }).title, "Summary revised",
    bridgeKind + " chat:done fallback must retain the older card metadata");
  assert.strictEqual(fallbackUpdateCards.find(function (item) {
    return item.path === exportSummaryPath;
  }).title, "Summary export",
    bridgeKind + " chat:done fallback must not borrow metadata from the newer card");

  // Re-presenting after a user request appends a visible feedback card.
  await harness.emit("chat:user_message", { session_id: sessionId, content: "再把 report 给我看一次" });
  presentArtifact("tool-present-report-again", reportPath, "Report again");
  const feedbackCardState = bridge.state.get("chat");
  const feedbackCards = feedbackCardState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(feedbackCards.length, 5,
    "a user-requested re-presentation of an unchanged artifact must append a visible new card");
  const reportCards = feedbackCards.filter(function (item) {
    return /report\.md$/.test(item.path || "");
  });
  assert.strictEqual(reportCards.length, 2,
    "the original report card and the user-requested one must coexist");
  assert.strictEqual(feedbackCards[feedbackCards.length - 1].title, "Report again",
    "the appended card must carry the fresh presentation title");

  const replayFirstPresentId = "replay-present-snake-absolute";
  const replayRelativeUpdateId = "replay-present-snake-relative";
  durable = {
    metadata: { id: sessionId, title: "Presentation identity", message_count: 5 },
    messages: [
      { role: "assistant", content: [{
        type: "tool_use",
        id: replayFirstPresentId,
        name: "present_artifact",
        input: {
          path: "snake-game.html",
          title: "Snake game v1",
          description: "First presentation",
        },
      }] },
      { role: "user", content: [{
        type: "tool_result",
        tool_use_id: replayFirstPresentId,
        content: JSON.stringify({ ok: true, abs_path: absoluteArtifactPath }),
      }] },
      { role: "assistant", content: [{ type: "text", text: "First version ready." }] },
      { role: "assistant", content: [{
        type: "tool_use",
        id: replayRelativeUpdateId,
        name: "present_artifact",
        input: {
          path: "snake-game.html",
          title: "Snake game v3",
          description: "Latest replayed presentation",
        },
      }] },
      { role: "user", content: [{
        type: "tool_result",
        tool_use_id: replayRelativeUpdateId,
        content: JSON.stringify({ ok: true }),
      }] },
    ],
    artifacts: [absoluteArtifactPath],
    transcript_revision: "rev-2",
  };
  const recoveryHarness = createBridgeHarness(null, { bridgeKind });
  recoveryHarness.handlers.load_session = function () { return durable; };
  await recoveryHarness.bridge.sessions.switchToSession(sessionId);

  const replayedCardState = recoveryHarness.bridge.state.get("chat");
  const replayedArtifactCards = replayedCardState.chatItems.filter(function (item) {
    return item.type === "artifact_card";
  });
  assert.strictEqual(replayedArtifactCards.length, 1,
    "session replay must reconcile repeated presentations to one artifact card");
  assert.strictEqual(replayedArtifactCards[0].path, absoluteArtifactPath,
    "session replay must preserve the first presentation's absolute openable path");
  assert.strictEqual(replayedArtifactCards[0].title, "Snake game v3",
    "session replay must apply the latest relative presentation metadata");
  assert.strictEqual(replayedArtifactCards[0].description, "Latest replayed presentation",
    "session replay must apply the latest presentation description");
  assert.strictEqual(replayedCardState.chatItems.indexOf(replayedArtifactCards[0]), 0,
    "session replay must retain the first presentation's card position after an update");
  assert.ok(replayedCardState.chatItems.some(function (item) {
    return item.type === "assistant" && item.text === "First version ready.";
  }), "the replay assertion must include transcript content between the two presentations");

  const questions = [{ id: "choice", header: "选择", question: "继续吗？", options: [] }];
  harness.emit("chat:user_input_required", {
    session_id: sessionId, id: "tool-question", questions,
  });
  harness.emit("chat:user_input_required", {
    session_id: sessionId, id: "tool-question", questions,
  });
  assert.strictEqual(
    bridge.state.get('chat').chatItems.filter(function (item) {
      return item.type === "user_input" && item.toolCallId === "tool-question";
    }).length,
    1,
    "a replayed user-input event must not create a second question card"
  );

  const planPayload = {
    session_id: sessionId,
    plan_id: "plan-stable-1",
    plan_snapshot: [{ step: "实现游戏", status: "pending" }],
  };
  harness.emit("chat:plan_ready", planPayload);
  harness.emit("chat:plan_ready", planPayload);
  assert.strictEqual(
    bridge.state.get('chat').chatItems.filter(function (item) {
      return item.type === "plan_card" && item.planId === planPayload.plan_id;
    }).length,
    1,
    "a replayed plan_ready event must not create a second plan card"
  );
}

async function remoteSessionDeletionConvergesPresentationState() {
  const harness = createBridgeHarness();
  const deletedId = "chat-deleted-remotely";
  const retainedId = "chat-retained-locally";
  harness.handlers.list_sessions = function () {
    return [
      { id: deletedId, title: "Delete me" },
      { id: retainedId, title: "Keep me" },
    ];
  };
  harness.handlers.list_archived_sessions = function () {
    return [{ id: deletedId, title: "Archived duplicate" }];
  };

  await harness.bridge.lifecycle.init();
  assert.strictEqual(await harness.bridge.sessions.switchToSession(deletedId), true);
  await harness.emit("session:deleted", { id: deletedId });

  const state = harness.bridge.state.get('sessions');
  assert.strictEqual(state.activeSessionId, null,
    "a remotely deleted active session must return the other client to draft state");
  assert.deepStrictEqual(Array.from(state.sessions, function (session) { return session.id; }), [retainedId]);
  assert.strictEqual(state.archivedSessions.some(function (session) { return session.id === deletedId; }), false);
}

async function multipleKnowledgeMountBehavior() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-multi-kb"), true);
  let serverMounted = [];
  let serverRemoteMounted = [];
  let revision = 0;
  function snapshot() {
    revision += 1;
    return { revision, collections: serverMounted };
  }
  harness.handlers.session_add_mounted_collection = function (args) {
    const existing = serverMounted.find(function (entry) { return entry.collectionId === args.collectionId; });
    if (existing) existing.enabled = true;
    else serverMounted.push({ collectionId: args.collectionId, enabled: true });
    return snapshot();
  };
  harness.handlers.session_set_mounted_collection_enabled = function (args) {
    const existing = serverMounted.find(function (entry) { return entry.collectionId === args.collectionId; });
    if (existing) existing.enabled = !!args.enabled;
    return snapshot();
  };
  harness.handlers.session_remove_mounted_collection = function (args) {
    serverMounted = serverMounted.filter(function (entry) { return entry.collectionId !== args.collectionId; });
    return snapshot();
  };
  harness.handlers.session_unmount_collection = function () { serverMounted = []; return snapshot(); };
  harness.handlers.session_add_mounted_remote_collection = function (args) {
    const existing = serverRemoteMounted.find(function (entry) {
      return entry.serverId === args.serverId && entry.collectionId === args.collectionId;
    });
    if (existing) existing.enabled = true;
    else serverRemoteMounted.push({ serverId: args.serverId, collectionId: args.collectionId, enabled: true });
    return serverRemoteMounted;
  };
  harness.handlers.session_remove_mounted_remote_collection = function (args) {
    serverRemoteMounted = serverRemoteMounted.filter(function (entry) {
      return entry.serverId !== args.serverId || entry.collectionId !== args.collectionId;
    });
    return serverRemoteMounted;
  };

  await bridge.knowledge.mountCollection(7);
  await bridge.knowledge.mountCollection(8);
  let mounted = bridge.state.get('knowledge');
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedCollections)),
    [
      { collectionId: 7, enabled: true },
      { collectionId: 8, enabled: true },
    ],
    "adding a knowledge base must preserve existing mounts"
  );
  assert.strictEqual(mounted.mountedCollection, 7, "legacy field keeps the first enabled mount");

  await bridge.knowledge.setCollectionEnabled(7, false);
  mounted = bridge.state.get('knowledge');
  assert.strictEqual(mounted.mountedCollections[0].enabled, false);
  assert.strictEqual(mounted.mountedCollection, 8, "disabled mounts must not remain active for retrieval");

  await bridge.knowledge.removeCollection(8);
  mounted = bridge.state.get('knowledge');
  assert.strictEqual(mounted.mountedCollections.length, 1);
  assert.strictEqual(mounted.mountedCollections[0].collectionId, 7);
  assert.strictEqual(mounted.mountedCollection, null, "a disabled-only mount list has no legacy active id");

  await bridge.knowledge.mountCollection(7);
  await bridge.knowledge.mountRemoteCollection("cube", 101);
  mounted = bridge.state.get('knowledge');
  assert.strictEqual(mounted.mountedCollections[0].enabled, true, "mounting again re-enables in place");
  assert.strictEqual(mounted.mountedCollection, 7);
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedRemoteCollections)),
    [{ serverId: "cube", collectionId: 101, enabled: true }],
    "remote and local mounts must coexist before clearing all"
  );

  await bridge.knowledge.unmountCollection();
  mounted = bridge.state.get('knowledge');
  assert.deepStrictEqual(JSON.parse(JSON.stringify(mounted.mountedCollections)), []);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(mounted.mountedRemoteCollections)), [],
    "clearing all mounts must also remove remote collections");
  assert.deepStrictEqual(serverRemoteMounted, [], "the remote mount fact source must be cleared");
  const remoteRemove = harness.calls.find(function (call) {
    return call.cmd === "session_remove_mounted_remote_collection";
  });
  assert.strictEqual(remoteRemove.args.sessionId, "chat-multi-kb",
    "remove-all must keep remote cleanup bound to the clicked session");
  assert.strictEqual(mounted.mountedCollection, null, "clearing all mounts updates both state shapes");
}

async function queuedKnowledgeMountKeepsOriginalSession() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-origin"), true);
  const pending = deferred();
  harness.handlers.session_add_mounted_collection = function () { return pending.promise; };

  const mount = bridge.knowledge.mountCollection(7);
  await tick();
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-other"), true);
  pending.resolve({ revision: 1, collections: [{ collectionId: 7, enabled: true }] });
  await mount;

  const addCall = harness.calls.find(function (call) { return call.cmd === "session_add_mounted_collection"; });
  assert.strictEqual(addCall.args.sessionId, "chat-kb-origin",
    "a queued mutation must stay bound to the session active when the user clicked");
  const mounted = bridge.state.get("knowledge");
  assert.deepStrictEqual(JSON.parse(JSON.stringify(mounted.mountedCollections)), [],
    "a late response for another session must not overwrite the active session view");
}

async function staleKnowledgeSnapshotDoesNotCrossSessions() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const staleSnapshot = deferred();
  const staleReadStarted = deferred();
  harness.handlers.session_mounted_collections_snapshot = function (args) {
    if (args.sessionId === "chat-kb-stale") {
      staleReadStarted.resolve();
      return staleSnapshot.promise;
    }
    return { revision: 1, collections: [{ collectionId: 8, enabled: true }] };
  };

  const staleSwitch = bridge.sessions.switchToSession("chat-kb-stale");
  await staleReadStarted.promise;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-current"), true);
  staleSnapshot.resolve({ revision: 9, collections: [{ collectionId: 7, enabled: true }] });
  assert.strictEqual(await staleSwitch, false);

  const mounted = bridge.state.get("knowledge");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedCollections)),
    [{ collectionId: 8, enabled: true }],
    "a late snapshot from the previous session must not overwrite the current session"
  );
  assert.strictEqual(mounted.mountedCollectionsRevision, 1);
}

async function remoteKnowledgeMountSnapshotDeduplicatesCollections() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-remote"), true);
  harness.handlers.session_mounted_collections_snapshot = function () {
    return {
      revision: 2,
      collections: [
        { collectionId: 7, enabled: false },
        { collection_id: 7, enabled: true },
        { collection_id: 8, enabled: true },
      ],
    };
  };

  await harness.emit("remote_control:kb_mount_changed", {
    session_id: "chat-kb-remote",
    revision: 2,
    collections: [
      { collection_id: 7, enabled: false },
      { collection_id: 7, enabled: true },
      { collection_id: 8, enabled: true },
    ],
  });
  await tick();
  await tick();

  const mounted = bridge.state.get("knowledge");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedCollections)),
    [
      { collectionId: 7, enabled: false },
      { collectionId: 8, enabled: true },
    ],
    "remote mount snapshots must use the same first-entry-wins normalization as local mutations"
  );
  assert.strictEqual(mounted.mountedCollection, 8);
  assert.strictEqual(mounted.mountedCollectionsRevision, 2);
}

async function remoteKnowledgeDeletionEventRefreshesRemoteMounts() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  let serverRemoteMounted = [
    { serverId: "cube", collectionId: 7, enabled: true },
    { serverId: "cube", collectionId: 8, enabled: true },
    { serverId: "other", collectionId: 7, enabled: false },
  ];
  harness.handlers.session_mounted_remote_collections = function () {
    return serverRemoteMounted;
  };
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-remote-delete"), true);
  const readsBeforePayload = harness.calls.filter(function (call) {
    return call.cmd === "session_mounted_remote_collections";
  }).length;

  await harness.emit("remote_control:kb_mount_changed", {
    session_id: "chat-kb-remote-delete",
    revision: 0,
    collections: [],
    remote_collections: [
      { serverId: "cube", collectionId: 8, enabled: true },
      { serverId: "other", collectionId: 7, enabled: false },
    ],
  });

  let mounted = bridge.state.get("knowledge");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedRemoteCollections)),
    [
      { serverId: "cube", collectionId: 8, enabled: true },
      { serverId: "other", collectionId: 7, enabled: false },
    ],
    "the post-delete event must immediately remove only the exact server and collection mount"
  );
  assert.strictEqual(
    harness.calls.filter(function (call) {
      return call.cmd === "session_mounted_remote_collections";
    }).length,
    readsBeforePayload,
    "an authoritative event payload must take priority over an extra IPC read"
  );

  serverRemoteMounted = [{ serverId: "other", collectionId: 7, enabled: false }];
  await harness.emit("remote_control:kb_mount_changed", {
    session_id: "chat-kb-remote-delete",
    revision: 0,
    collections: [],
  });
  await tick();
  await tick();
  mounted = bridge.state.get("knowledge");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(mounted.mountedRemoteCollections)),
    [{ serverId: "other", collectionId: 7, enabled: false }],
    "events from older producers must re-read the remote mount fact source"
  );
}

async function draftKnowledgeMountsCreateOneSession() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const create = deferred();
  const serverMounted = [];
  let revision = 0;
  harness.handlers.create_session = function () { return create.promise; };
  harness.handlers.session_add_mounted_collection = function (args) {
    serverMounted.push({ collectionId: args.collectionId, enabled: true });
    revision += 1;
    return { revision, collections: serverMounted };
  };

  const first = bridge.knowledge.mountCollection(7);
  const second = bridge.knowledge.mountCollection(8);
  await tick();
  assert.strictEqual(harness.calls.filter(function (call) { return call.cmd === "create_session"; }).length, 1,
    "rapid draft mounts must share one serialized session creation");
  create.resolve({ id: "chat-kb-created" });
  await Promise.all([first, second]);

  const addCalls = harness.calls.filter(function (call) { return call.cmd === "session_add_mounted_collection"; });
  assert.strictEqual(addCalls.length, 2);
  assert.ok(addCalls.every(function (call) { return call.args.sessionId === "chat-kb-created"; }),
    "all draft mounts must target the one materialized session");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(bridge.state.get("knowledge").mountedCollections)),
    [{ collectionId: 7, enabled: true }, { collectionId: 8, enabled: true }]
  );
}

async function draftKnowledgeQueueStaysOnMaterializedSessionAfterSwitch() {
  const harness = createBridgeHarness();
  const bridge = harness.bridge;
  const firstMutation = deferred();
  const firstMutationStarted = deferred();
  let mutationCount = 0;
  harness.handlers.session_add_mounted_collection = function (args) {
    mutationCount += 1;
    if (mutationCount === 1) {
      firstMutationStarted.resolve();
      return firstMutation.promise;
    }
    return {
      revision: 2,
      collections: [
        { collectionId: 7, enabled: true },
        { collectionId: args.collectionId, enabled: true },
      ],
    };
  };

  const first = bridge.knowledge.mountCollection(7);
  const second = bridge.knowledge.mountCollection(8);
  await firstMutationStarted.promise;
  const materializedSessionId = harness.calls.find(function (call) {
    return call.cmd === "session_add_mounted_collection";
  }).args.sessionId;
  assert.strictEqual(await bridge.sessions.switchToSession("chat-kb-navigated"), true);
  firstMutation.resolve({ revision: 1, collections: [{ collectionId: 7, enabled: true }] });
  await Promise.all([first, second]);

  const addCalls = harness.calls.filter(function (call) { return call.cmd === "session_add_mounted_collection"; });
  assert.strictEqual(addCalls.length, 2);
  assert.ok(addCalls.every(function (call) { return call.args.sessionId === materializedSessionId; }),
    "queued draft mounts must remain on their shared materialized session after navigation");
  assert.deepStrictEqual(
    JSON.parse(JSON.stringify(bridge.state.get("knowledge").mountedCollections)),
    [],
    "background draft mutations must not leak into the newly active session"
  );
}

// Issue #821: behavioral check of the shared CRON subset validator — the
// same accept/reject boundary creation_requests.rs and server.py enforce
// structurally, plus the engine's deterministic semantics (field bounds,
// range order, step, names, impossible dates): an expression the engine
// would reject must read invalid so the editor holds it as a local draft
// instead of bouncing a save off the bridge and wedging the panel.
function scheduleCronExprBehavior() {
  assert.strictEqual(scheduleCronExpr.parseCronExprFields(' 30  9 1 * * ').length, 5);
  assert.strictEqual(scheduleCronExpr.parseCronExprFields('30\t9\u30001 * *').length, 5);
  assert.strictEqual(scheduleCronExpr.cronExprInvalid('30 9 1 * *'), false);
  assert.strictEqual(scheduleCronExpr.cronExprInvalid('0 9-18 1,15 * MON-FRI'), false);
  assert.strictEqual(scheduleCronExpr.cronExprInvalid('15 9 */2 * *'), false);
  assert.strictEqual(scheduleCronExpr.cronExprInvalid('5 9 1 JAN *'), false);
  for (const good of [
    '059 9 1 * *', '30 9 29 2 *', '0 9 31 2,3 *', '30 9 30 2,4 *',
    '30 9 1-5/2 * *', '30 9 5/2 * *', '30 9 1 * 7', '30 9 1 JAN/2 *',
    '30\t9 1 * *',
    // U+0085 (NEL) is Unicode White_Space: the watcher's split_whitespace
    // and server.py's str.split() both split it, so the mirror must too
    // (round-3 review minor 2 — the class used to miss exactly this char).
    '30\u00859\u00851\u0085*\u0085*', '\u008530 9 1 * *\u0085',
  ]) {
    assert.strictEqual(scheduleCronExpr.cronExprInvalid(good), false, good);
  }
  for (const bad of [
    '', '30 9 1 *', '30 9 1 * * *', '*/5 * * * *', '0,30 * * * *', '5-55/10 * * * *',
    '60 9 1 * *', 'abc 9 1 * *', '30 9 1,3 * *;BYDAY=MO', '30 9 1,,3 * *', '30 9 1 * ?',
    '30 99 1 * *', '30 9 32 * *', '30 9 1 13 *', '30 9 1 * 8',
    '30 9 31 2 *', '30 9 30 2 *', '30 9 31 2,4 *', '30 9 5-1 * *',
    '30 9 1-5/0 * *', '30 9 1/0 * *', '30 9 1 * MON/0', '30 9 1 * XYZ',
    '99999999999999999999 9 1 * *', '\uFEFF30 9 1 * *', '30 9 1 * *\u001c',
  ]) {
    assert.strictEqual(scheduleCronExpr.cronExprInvalid(bad), true, bad);
  }
  assert.deepStrictEqual(scheduleCronExpr.fixedCronTime('30 9 1 * *'), { minute: '30', hour: '09' });
  assert.deepStrictEqual(scheduleCronExpr.fixedCronTime('05 8 31 * *'), { minute: '05', hour: '08' });
  assert.deepStrictEqual(scheduleCronExpr.fixedCronTime('059 9 1 * *'), { minute: '59', hour: '09' });
  assert.strictEqual(scheduleCronExpr.fixedCronTime('0 9-18 1 * *'), null);
  assert.strictEqual(scheduleCronExpr.fixedCronTime('* 9 1 * *'), null);
  assert.strictEqual(scheduleCronExpr.fixedCronTime('30 99 1 * *'), null);
  assert.strictEqual(scheduleCronExpr.cronExprWithTime('30 9 1 * *', '07:05'), '5 7 1 * *');
  assert.strictEqual(scheduleCronExpr.cronExprWithTime('059 9 1 * *', '07:05'), '5 7 1 * *');
  assert.strictEqual(scheduleCronExpr.cronExprWithTime('0 9-18 1 * *', '07:05'), '0 9-18 1 * *');
}

// (#900 review P2, fixwave 2): the backend accepts and stores whitespace-
// padded KEY=VALUE rules (validate_product_rrule / server.py both trim keys
// and values), so the detail editor's field map must project them the same
// way — the weekly-fallback misread used to turn a CRON time edit into
// appended BYHOUR/BYMINUTE the domain refuses, and the bounced patch then
// wedged the pending-patch flush on every later action. Drive the real
// save → detail time-edit chain through the extracted module.
function scheduleRruleFieldsBehavior() {
  assert.deepStrictEqual(
    scheduleRruleFields.parseScheduleFields('FREQ = CRON;EXPR=30 9 1 * *'),
    { FREQ: 'CRON', EXPR: '30 9 1 * *' },
    'spaces around the separator must not orphan the FREQ field'
  );
  assert.deepStrictEqual(
    scheduleRruleFields.parseScheduleFields('FREQ= CRON; EXPR=30 9 1 * *'),
    { FREQ: 'CRON', EXPR: '30 9 1 * *' },
    'a space-padded mid-rule segment must parse like the engine segment trim'
  );
  assert.deepStrictEqual(
    scheduleRruleFields.parseScheduleFields('=X;FREQ=WEEKLY'),
    { FREQ: 'WEEKLY' },
    'an empty-key segment stays skipped without hiding the real fields'
  );
  // the padded CRON rule projects to the CRON editor, not the weekly fallback
  const editor = scheduleRruleFields.scheduleEditorValue('FREQ = CRON;EXPR=30 9 1 * *');
  assert.strictEqual(editor.repeat, 'cron');
  assert.strictEqual(editor.cronExpr, '30 9 1 * *');
  assert.strictEqual(editor.time, '09:30');
  assert.strictEqual(editor.hasTimeAnchor, true);
  // the real chain: a detail time edit rewrites the CRON expression in place
  // instead of appending BYHOUR/BYMINUTE to it
  assert.strictEqual(
    scheduleRruleFields.buildRrule('FREQ = CRON;EXPR=30 9 1 * *', 'time', '07:05'),
    'FREQ=CRON;EXPR=5 7 1 * *'
  );
  // value trim also rescues ONCE time edits on padded AT segments
  assert.strictEqual(
    scheduleRruleFields.buildRrule('FREQ = ONCE; AT = 2027-06-01T09:30', 'time', '08:15'),
    'FREQ=ONCE;AT=2027-06-01T08:15'
  );
  // round-trip re-emission: keys land in the backend's uppercase form,
  // values stay verbatim (the stored rule is normalized upstream) and
  // lose only the separator padding
  assert.strictEqual(
    scheduleRruleFields.serializeScheduleFields(
      scheduleRruleFields.parseScheduleFields('freq = weekly ; byday = MO,WE ; byhour = 9 ; byminute = 30')
    ),
    'FREQ=weekly;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30'
  );
  // canonical weekly rules keep their existing edit shape
  assert.strictEqual(
    scheduleRruleFields.buildRrule('FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30', 'time', '07:05'),
    'FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=7;BYMINUTE=5'
  );
  // #900 review P2 (round 2): the backend trims keys and values with the
  // full Unicode White_Space set and persistence's outer trim preserves an
  // INTERNAL U+0085, so `FREQ\u0085=CRON` / `FREQ=CRON\u0085` are valid
  // stored rules the guard and Rust parser both accept — JS trim() used to
  // leave them orphaned and re-wedge the pending patch. The padded
  // spellings must project to the CRON editor and survive a real time edit
  // (guard → stored-rule projection → time-edit round trip, padding
  // adjacent to '=').
  assert.deepStrictEqual(
    scheduleRruleFields.parseScheduleFields('FREQ\u0085=CRON;EXPR=30 9 1 * *'),
    { FREQ: 'CRON', EXPR: '30 9 1 * *' },
    'a U+0085-padded key must not orphan the field'
  );
  assert.deepStrictEqual(
    scheduleRruleFields.parseScheduleFields('FREQ=CRON\u0085;EXPR=30 9 1 * *'),
    { FREQ: 'CRON', EXPR: '30 9 1 * *' },
    'a U+0085-padded value must not split the classification'
  );
  const paddedKeyEditor = scheduleRruleFields.scheduleEditorValue('FREQ\u0085=CRON;EXPR=30 9 1 * *');
  assert.strictEqual(paddedKeyEditor.repeat, 'cron', 'padded-key rule must project to the CRON editor');
  assert.strictEqual(
    scheduleRruleFields.buildRrule('FREQ\u0085=CRON;EXPR=30 9 1 * *', 'time', '07:05'),
    'FREQ=CRON;EXPR=5 7 1 * *',
    'a padded-key rule must rewrite the CRON expression, not append BYHOUR/BYMINUTE'
  );
  const paddedValueEditor = scheduleRruleFields.scheduleEditorValue('FREQ=CRON\u0085;EXPR=30 9 1 * *');
  assert.strictEqual(paddedValueEditor.repeat, 'cron', 'padded-value rule must project to the CRON editor');
  assert.strictEqual(
    scheduleRruleFields.buildRrule('FREQ=CRON\u0085;EXPR=30 9 1 * *', 'time', '07:05'),
    'FREQ=CRON;EXPR=5 7 1 * *',
    'a padded-value rule must rewrite the CRON expression, not append BYHOUR/BYMINUTE'
  );
}

// Round-3 review M2 (issue #821): the chat draft fence auto-creates with the
// model's rrule and the engine accepts the full cron vocabulary, so the
// shared helpers must structurally reject out-of-subset CRON drafts — the
// one product constraint with no engine backstop. Run the real helpers file
// in a bare context and drive the exported predicate like the lane does.
function scheduledTaskDraftCronRejectBehavior() {
  const helpersContext = {
    window: {},
    console: { log: function () {}, warn: function () {}, error: function () {} },
  };
  vm.runInNewContext(bridgeSharedHelpers, helpersContext, { filename: 'bridge-shared-helpers.js' });
  const reject = helpersContext.window.PinvouBridgeShared
    .create('tauriScheduled', {}).scheduledTaskDraftCronReject;
  assert.strictEqual(typeof reject, 'function');
  // out-of-subset CRON drafts are refused, with gate-aligned wording
  assert.match(reject('FREQ=CRON;EXPR=*/5 * * * *'), /minute field must be a fixed value/);
  assert.match(reject('FREQ=CRON;EXPR=0,30 9 1 * *'), /minute field must be a fixed value/);
  assert.match(reject('FREQ=CRON;EXPR=30 9 1 * *;BYDAY=MO'), /unsupported field/);
  assert.match(reject('FREQ=CRON;BYDAY=MO'), /requires EXPR/);
  assert.match(reject('FREQ=CRON;EXPR=30 9 1 *'), /exactly 5 fields/);
  assert.match(reject('FREQ=CRON;EXPR=abc 9 1 * *'), /fixed value/);
  assert.match(reject('FREQ=CRON;EXPR=30 9 1,,3 * *'), /empty list item/);
  // everything the engine rejects on its own stays engine's error: the
  // structural subset passes it through so the engine message surfaces
  assert.strictEqual(reject('FREQ=CRON;EXPR=30 9 1 * *'), null);
  assert.strictEqual(reject('freq=cron;expr=05 08 31 JAN *'), null);
  // deliberately out of scope: impossible dates are the engine's semantic
  // authority — the guard must not duplicate the editor mirror here
  assert.strictEqual(reject('FREQ=CRON;EXPR=30 9 31 2 *'), null);
  // non-CRON drafts are untouched (engine validates those shapes itself)
  assert.strictEqual(reject('FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30'), null);
  assert.strictEqual(reject('FREQ=ONCE;AT=2027-06-01T09:30'), null);
  assert.strictEqual(reject('FREQ=HOURLY;INTERVAL=6;BYMINUTE=0'), null);
  // #900 review P2: classify AFTER parsing — reordered, space-padded and
  // duplicate-FREQ spellings are all engine-valid CRON drafts the old
  // startsWith prefix check waved through without the product fence.
  assert.match(
    reject('EXPR=*/5 * * * *;FREQ=CRON'),
    /minute field must be a fixed value/,
    'reordered EXPR-first must still be classified as CRON and refused'
  );
  assert.match(
    reject('FREQ = CRON;EXPR=*/5 * * * *'),
    /minute field must be a fixed value/,
    'space-padded FREQ must still be classified as CRON and refused'
  );
  assert.match(
    reject('FREQ = cron;EXPR=*/5 * * * *'),
    /minute field must be a fixed value/,
    'the effective FREQ is compared case-insensitively'
  );
  assert.match(
    reject('FREQ=WEEKLY;FREQ=CRON;EXPR=*/5 * * * *'),
    /duplicate field\(s\) FREQ/,
    'duplicate FREQ with an effective CRON must be rejected, not last-wins accepted'
  );
  assert.strictEqual(
    reject('FREQ=WEEKLY;FREQ=WEEKLY;BYDAY=MO'),
    null,
    'duplicates on a non-CRON effective FREQ stay engine\'s business'
  );
  // #900 review P3: the EXPR split uses the editor's exact Unicode
  // White_Space set — U+0085 is a valid separator for the engine and the
  // editor, and must not be refused by this final product entry point.
  assert.strictEqual(
    reject('FREQ=CRON;EXPR=30\u00859\u00851\u0085*\u0085*'),
    null,
    'a U+0085-separated minute-fixed EXPR must pass the fence'
  );
  assert.match(
    reject('FREQ=CRON;EXPR=*/5\u00859\u00851\u0085*\u0085*'),
    /minute field must be a fixed value/,
    'a U+0085-separated wildcard-minute EXPR must still be refused'
  );
  // #900 review P3 (round 2): JS trim() misses U+0085, which the engine
  // trims — edge padding used to orphan the key (dodging classification
  // entirely) or leave a phantom empty field the editor never sees.
  assert.strictEqual(
    reject('FREQ=CRON;EXPR=\u008530 9 1 * *'),
    null,
    'a U+0085 edge-padded fixed-minute EXPR must pass like the editor'
  );
  assert.strictEqual(
    reject('FREQ=CRON;EXPR=30 9 1 * *\u0085'),
    null,
    'trailing U+0085 edge padding must not become a phantom sixth field'
  );
  assert.match(
    reject('\u0085FREQ=CRON;EXPR=*/5 9 1 * *'),
    /minute field must be a fixed value/,
    'a U+0085-padded rrule is an engine-valid CRON draft the fence must still refuse'
  );
  assert.match(
    reject('FREQ=CRON\u0085;EXPR=*/5 9 1 * *'),
    /minute field must be a fixed value/,
    'a U+0085-padded value must not split the FREQ classification'
  );
}

  /// (#900 review P2, fixwave): the reordered / space-padded / duplicate-FREQ
  /// spellings drive the ACTUAL auto-create path (chat auto-create is the
  /// surface that must carry the product fence) — none may reach the
  /// backend creation command; each surfaces the cron rejection through the
  /// creation error instead.
  function cronGuardRefusesVariantsThroughAutoCreate() {
    const helpersContext = {
      window: {},
      console: { log: function () {}, warn: function () {}, error: function () {} },
    };
    vm.runInNewContext(bridgeSharedHelpers, helpersContext, { filename: 'bridge-shared-helpers.js' });
    const state = { scheduledTaskError: null };
    const invokes = [];
    const api = helpersContext.window.PinvouBridgeShared.create('tauriScheduled', {
      state,
      notify() {},
      bt(key) { return key; },
      invoke(name) { invokes.push(name); return Promise.reject(new Error('backend must not be reached')); },
      runSyncOnSession(sessionId, fn) { fn(); },
      addSystemItem() {},
      scheduledTaskAutoCreateInFlight: { value: {} },
      scheduledTaskAutoCreateSeq: { value: 0 },
    });
    const variants = [
      'EXPR=*/5 * * * *;FREQ=CRON',
      'FREQ = CRON;EXPR=*/5 * * * *',
      'FREQ=WEEKLY;FREQ=CRON;EXPR=*/5 * * * *',
    ];
    return Promise.all(variants.map(function (rrule, index) {
      return new Promise(function (resolve) {
        api.autoCreateScheduledTaskDraft({ rrule, name: 'n' + index }, 'session-' + index);
        setTimeout(resolve, 0);
      });
    })).then(function () {
      assert.strictEqual(
        invokes.indexOf('create_scheduled_task'), -1,
        'no variant may reach the backend creation command; got: ' + invokes.join(',')
      );
      assert.ok(
        state.scheduledTaskError && /invalid rrule/.test(JSON.stringify(state.scheduledTaskError)),
        'each variant surfaces the cron rejection through the creation error: ' +
        JSON.stringify(state.scheduledTaskError)
      );
    });
  }

let suiteCompleted = false;
process.once('beforeExit', () => {
  if (!suiteCompleted && !process.exitCode) {
    console.error('Scheduled tasks tests stopped before the final assertion');
    process.exitCode = 1;
  }
});

Promise.resolve()
  .then(scheduleCronExprBehavior)
  .then(scheduleRruleFieldsBehavior)
  .then(scheduledTaskDraftCronRejectBehavior)
  .then(cronGuardRefusesVariantsThroughAutoCreate)
  .then(subscriptionSnapshotsAvoidTranscriptDeepClone)
  .then(reentrantSubscriptionNotificationsStayOrdered)
  .then(persistentSubscriptionSnapshotsPreserveJsonEdges)
  .then(persistentSubscriptionSnapshotsRejectUnsupportedValues)
  .then(function () { return longSessionStreamingCoalescesNotifications("tauri"); })
  .then(function () { return longSessionStreamingCoalescesNotifications("web"); })
  .then(function () { return streamNotificationTimerFallback("tauri"); })
  .then(function () { return streamNotificationTimerFallback("web"); })
  .then(function () { return backgroundSessionFirstDeltaPublishesViaFrame("tauri"); })
  .then(function () { return backgroundSessionFirstDeltaPublishesViaFrame("web"); })
  .then(function () { return reasoningDeltaCoalescesNotifications("tauri"); })
  .then(function () { return reasoningDeltaCoalescesNotifications("web"); })
  .then(function () { return webAdmissionRejectFlushesStreamHtmlBeforeReset(); })
  .then(function () { return toolEndFlushesStreamHtmlBeforeReset("tauri"); })
  .then(function () { return toolEndFlushesStreamHtmlBeforeReset("web"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "web",
    { id: "web-flush-req-input", name: "request_user_input", args: {} },
    { id: "web-flush-req-input", name: "request_user_input", output: "ok", success: true },
    "req-input"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "web",
    { id: "web-flush-artifact-fail", name: "present_artifact", args: { path: "tail.png" } },
    { id: "web-flush-artifact-fail", name: "present_artifact", output: "boom", success: false },
    "artifact-fail"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "web",
    { id: "web-flush-artifact-ok", name: "present_artifact", args: { path: "tail.png" } },
    { id: "web-flush-artifact-ok", name: "present_artifact", output: "tail.png", success: true },
    "artifact-ok"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "tauri",
    { id: "tauri-flush-req-input", name: "request_user_input", args: {} },
    { id: "tauri-flush-req-input", name: "request_user_input", output: "ok", success: true },
    "req-input"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "tauri",
    { id: "tauri-flush-artifact-fail", name: "present_artifact", args: { path: "tail.png" } },
    { id: "tauri-flush-artifact-fail", name: "present_artifact", output: "boom", success: false },
    "artifact-fail"); })
  .then(function () { return terminalToolEndBranchFlushesStreamHtmlBeforeReset(
    "tauri",
    { id: "tauri-flush-artifact-ok", name: "present_artifact", args: { path: "tail.png" } },
    { id: "tauri-flush-artifact-ok", name: "present_artifact", output: "tail.png", success: true },
    "artifact-ok"); })
  .then(multipleKnowledgeMountBehavior)
  .then(queuedKnowledgeMountKeepsOriginalSession)
  .then(staleKnowledgeSnapshotDoesNotCrossSessions)
  .then(remoteKnowledgeMountSnapshotDeduplicatesCollections)
  .then(remoteKnowledgeDeletionEventRefreshesRemoteMounts)
  .then(draftKnowledgeMountsCreateOneSession)
  .then(draftKnowledgeQueueStaysOnMaterializedSessionAfterSwitch)
  .then(interruptedWebSessionDownloadReleasesItsLease)
  .then(lostFirstWebSessionChunkStillHasCancellableLease)
  .then(mismatchedEchoedDownloadIdCancelsBothLeases)
  .then(olderDesktopUsesServerGeneratedSessionDownloadId)
  .then(sessionDownloadWaitsForCapabilitySnapshot)
  .then(sessionDownloadCapabilityWaitStopsOnDisconnect)
  .then(sessionDownloadCapabilityWaitRejectsAlreadyOfflineDesktop)
  .then(sessionDownloadCapabilityWaitClosesLostDisconnectEventRace)
  .then(sessionDownloadCapabilityWaitHasTimeout)
  .then(sessionDownloadCapabilityGraceExpiryFailsOnce)
  .then(sessionDownloadCapabilityGraceSupersededByDraftFailsSilently)
  .then(deepSeekTurnTimelineLifecycleBehavior)
  .then(function () { return internalSubagentHandoffStaysOutOfPresentation("tauri"); })
  .then(function () { return internalSubagentHandoffStaysOutOfPresentation("web"); })
  .then(currentInternalProvenanceAndEnvelopeStayOutOfPresentation)
  .then(autoTitleSkipsInternalAndStripsTurnMeta)
  .then(webLiveEnvelopeStaysOutOfPresentation)
  .then(multiAgentToggleFailureIsRoutedToTriggerSession)
  .then(draftToggleFailureAbortsFirstSend)
  .then(scheduledRunViewExitBehavior)
  .then(scheduledRunNowPollStopsOnTerminalBehavior)
  .then(scheduledRunNowSidebarLinkBehavior)
  .then(scheduledRecentRunsShowAllBehavior)
  .then(scheduledCreateListRefreshBehavior)
  .then(scheduledRunNavigationBehavior)
  .then(scheduledRunUnreadBehavior)
  .then(openingRunningMarksBusyBeforeHydration)
  .then(followupQueuedUntilScheduledInitialTurnTerminal)
  .then(webFollowupQueuedUntilScheduledInitialTurnTerminal)
  .then(busySendSteersIntoEngineAndSettlesChip)
  .then(removeQueuedSteeredChipWithdrawsFromEngine)
  .then(removeQueuedBeforeSteerIdBackfillWithdrawsOnBackfill)
  .then(attachmentQueuedChipCancelNeverTouchesEngine)
  .then(function () { return queuedMessageActionsReorderAndEditPlainItems("tauri"); })
  .then(function () { return queuedMessageActionsReorderAndEditPlainItems("web"); })
  .then(function () { return queuedSceneEditRebuildsInternalPayload("tauri"); })
  .then(function () { return queuedSceneEditRebuildsInternalPayload("web"); })
  .then(function () { return queuedEditWithEmptyMetaPayloadStaysPlain("tauri"); })
  .then(function () { return queuedEditWithEmptyMetaPayloadStaysPlain("web"); })
  .then(desktopBusyAdmissionOnlyMessageKeepsFullContract)
  .then(editQueuedSteerWithdrawsBeforeChangingPayload)
  .then(editQueuedSteerRefusesUncertainWithdrawal)
  .then(editQueuedDroppedBeforeNotPendingRestoresOriginal)
  .then(editQueuedDroppedBeforeTimeoutRestoresOriginal)
  .then(editQueuedSteerUnchangedTextKeepsSteer)
  .then(prioritizeQueuedSteerPromotesVisuallyWithoutWithdrawal)
  .then(prioritizeQueuedSteerBehindSteerRefuses)
  .then(interruptQueuedSteeredChipWithdrawsBeforeSending)
  .then(() => interruptQueuedFailureRestoresChipToQueue())
  .then(() => interruptQueuedFailureRestoresChipToQueue(true))
  .then(interruptQueuedWhileIdleSendsWithoutCancel)
  .then(steerInvokeHangTimesOutAndRestoresInput)
  .then(interruptQueuedFailureLeavesFlushableChip)
  .then(interruptAndSendTimeoutWhileBusyFailsWithoutSending)
  .then(interruptAndSendWaitsForMatchingGenerationDone)
  .then(steerCommittedBeforeBackfillSettlesViaStash)
  .then(interruptAndSendPreRegistersDoneListener)
  .then(steerLateSuccessAfterTimeoutWithdraws)
  .then(steerSettleWatchdogDegradesStuckChip)
  .then(mainPathSendFailureRejectsToCaller)
  .then(interruptQueuedCommittedSteerDoesNotResend)
  .then(interruptQueuedNotPendingExpiryRestoresInput)
  .then(interruptQueuedNotPendingDroppedSettlesAsRestore)
  .then(interruptQueuedRetiredSteerResends)
  .then(steerChipStaysSubscriptionSafeDuringStream)
  .then(steerCommittedBubbleIsMidTurnAndHydratesClean)
  .then(zapOnNotBackfilledSteerWaitsThenWithdrawsAndResends)
  .then(zapOnNotBackfilledSteerNotPendingSkipsResend)
  .then(zapOnStashedDroppedRestoresTextImmediately)
  .then(zapOnSteerInvokeTimeoutRestoresTextWithoutSend)
  .then(secondZapWhileInterruptInFlightIsRejectedWithNotice)
  .then(steerFailureNoticeSuppressedWhenChipTakenByX)
  .then(transcriptFallbackTailScanTerminatesWithoutEnoughUserTail)
  .then(transcriptFallbackSkipsSteerIdChips)
  .then(steerDroppedByEngineRestoresDraftText)
  .then(steerSettleWatchdogNotPendingRemovesChipWithoutResend)
  .then(steerSettleWatchdogEngineErrRestoresWithoutResend)
  .then(steerSettleWatchdogWithdrawTimeoutRestoresWithoutResend)
  .then(interruptQueuedWithdrawTimeoutWaitsForReconcile)
  .then(interruptQueuedWithdrawRejectionWaitsForReconcile)
  .then(steerDropRestoresAccumulateAcrossChips)
  .then(steerDropRestoresToOwningBackgroundSession)
  .then(prefillRecoveryAppendFlagContract)
  .then(interruptQueuedCancelInvokeHangRestoresChip)
  .then(interruptAndSendCancelInvokeTimeoutRejects)
  .then(steerTimeoutDoesNotClobberFreshInput)
  .then(steerTimeoutWhileSwitchedAwayUnblocksBackgroundQueue)
  .then(withdrawTooLateCommittedStillBubbles)
  .then(transcriptFallbackRecoversAfterCompactionShrink)
  .then(transcriptFallbackRoutesByEventSessionNotActiveQueue)
  .then(terminalEventWinsStaleRunningOpen)
  .then(completedRunReopenPreservesStreamingFollowup)
  .then(scheduledDoneBeforeBufferCreatesTerminalTombstone)
  .then(authoritativeTurnSyncDoesNotCrossSessions)
  .then(authoritativeHydrateDropsReplayedAssistantTail)
  .then(interruptedTurnRetainsDisplayOnlyPartial)
  .then(remoteInterruptedTurnKeepsItsDisplayPosition)
  .then(interruptedTurnWithoutUserItemDropsPartial)
  .then(localCompletedTurnNeverBlocksTheNextMessage)
  .then(completedTurnWaitsForAssistantInAuthoritySnapshot)
  .then(completedTurnUsesCommittedRevisionAsAuthority)
  .then(completedTurnKeepsWarningWhenRevisionMismatches)
  .then(completedTurnAdoptsLateCommittedRevision)
  .then(completedTurnFallsBackWhenSnapshotLacksRevision)
  .then(completedTurnAdoptsRevisionBumpDuringRetry)
  .then(editLastTurnBlockedWhileAuthorityReconcilePending)
  .then(function () { return editLastTurnCutsAtRealUserMessageBeforeToolResult("tauri"); })
  .then(function () { return editLastTurnCutsAtRealUserMessageBeforeToolResult("web"); })
  .then(function () { return rejectedEditRestoresAuthoritativeTranscript("tauri"); })
  .then(function () { return rejectedEditRestoresAuthoritativeTranscript("web"); })
  .then(desktopSendChecksTheDisplayedMode)
  .then(desktopSteerBindsTheCapturedNativeTurn)
  .then(desktopCheckedSteerRecoveryDoesNotResend)
  .then(desktopCheckedDropKeepsChipWhenRecoveryIsFull)
  .then(desktopQueueRefusalPreservesOrderAfterHeldChipSettles)
  .then(desktopCheckedWatchdogUsesLiveQueue)
  .then(desktopDirectModeRefusalWakesOrdinaryQueue)
  .then(desktopQueueIgnoresLateModeAcknowledgments)
  .then(desktopLateRejectionKeepsSuccessorStreaming)
  .then(desktopQueueKeepsStaleHeadDuringModeRefresh)
  .then(desktopQueueResumesInItsConfirmedMode)
  .then(() => desktopQueueResumesInItsConfirmedMode(true))
  .then(desktopExplicitModeSwitchResumesParkedQueue)
  .then(desktopPendingGuardrailChangeDoesNotInventMode)
  .then(desktopPlanContinueDoesNotConfirmQueuedYolo)
  .then(() => desktopPlanContinueRetainsCardAfterModeRefusal('yolo'))
  .then(() => desktopPlanContinueRetainsCardAfterModeRefusal('auto'))
  .then(desktopBackgroundReplyUsesNativeSessionMode)
  .then(() => desktopRejectionRestoresItsOwningDraft('session_mode_changed'))
  .then(() => desktopRejectionRestoresItsOwningDraft('session_turn_in_progress'))
  .then(desktopReplanRequiresVisiblePlanMode)
  .then(desktopQuietHydrationKeepsThePlanRetryCard)
  .then(desktopLateReplanRefusalRestoresTheCard)
  .then(webNavigationReopensReplanWithoutRestoringItsPrompt)
  .then(() => webNavigationReopensReplanWithoutRestoringItsPrompt(true))
  .then(() => webNavigationReopensReplanWithoutRestoringItsPrompt(true, 'yolo'))
  .then(desktopReviewTransferStaysQueuedAfterModeRefusal)
  .then(desktopBackgroundEventKeepsAnInFlightReviewTransfer)
  .then(desktopLateReviewFailureKeepsBothDrafts)
  .then(desktopReviewCanCloseWhileSavingBeforeDispatch)
  .then(webBackgroundEventKeepsAnInFlightReviewTransfer)
  .then(desktopLightningDoesNotFallBackToItsOldMode)
  .then(() => desktopFailedNonHeadLightningPreservesQueue(false))
  .then(() => desktopFailedNonHeadLightningPreservesQueue(true))
  .then(desktopMaterializedDraftDoesNotPublishAnUnconfirmedMode)
  .then(remoteAcceptPlanConvergesAcrossClients)
  .then(activePlanSurvivesUnrelatedTerminalHydrate)
  .then(activePlanHydrateMigratesTicketWithoutDuplicate)
  .then(planNotActiveRollbackFreezesStaleCard)
  .then(planTicketCommandsAndRemoteDiscardConverge)
  .then(discardPlanFailureRollbackFollowsTicketAuthority)
  .then(failedRunningOpenRollsBackOnlyItsProvisionalBusy)
  .then(concurrentFailedRunningOpensShareRollback)
  .then(scheduledOwnerRegistryIsBoundedAndProtectsLive)
  .then(scheduledBufferLruNeverEvictsLive)
  .then(scheduledRunningHydrationRaceBehavior)
  .then(function () { return presentationReconciliationUsesStableEventIdentity("tauri"); })
  .then(function () { return presentationReconciliationUsesStableEventIdentity("web"); })
  .then(scheduledUnreadPollingRaceBehavior)
  .then(scheduledTemplateSourcePersistenceBehavior)
  .then(scheduledSelectionGenerationBehavior)
  .then(scheduledRefreshDoesNotOverlap)
  .then(scheduledMutationErrorBehavior)
  .then(scheduledDeletePreservesHistoryAndSessionBuffers)
  .then(scheduledRecentRunsIgnoreStaleAggregate)
  .then(scheduledRunRecordSessionActionsBehavior)
  .then(scheduledSessionPersistenceBehavior)
  .then(scheduledDraftModelBehavior)
  .then(scheduledDeliveredTargetCompositionBehavior)
  .then(scheduledTaskWriteSanitizationBehavior)
  .then(remoteSessionDeletionConvergesPresentationState)
  .then(function () {
    suiteCompleted = true;
    console.log('PASS scheduled tasks unit');
  })
  // eslint-disable-next-line unicorn/prefer-top-level-await -- the smoke script already has an async main() structure
  .catch(function (error) {
    console.error(error && error.stack || error);
    process.exitCode = 1;
  });
