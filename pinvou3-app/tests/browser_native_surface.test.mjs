import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const browserView = readFileSync(
  path.join(projectRoot, 'src', 'features', 'browser', 'BrowserView.jsx'),
  'utf8',
);
const nativeSurfaceCoordinator = readFileSync(
  path.join(projectRoot, 'src', 'features', 'browser', 'native-surface-coordinator.js'),
  'utf8',
);
const browserManager = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'mod.rs'),
  'utf8',
);
const tauriApp = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'lib.rs'),
  'utf8',
);
const nativeHost = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'platform', 'host.rs'),
  'utf8',
);
const nativeState = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'platform', 'state.rs'),
  'utf8',
);
const nativePlatform = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'platform', 'mod.rs'),
  'utf8',
);
const linuxAutomation = readFileSync(
  path.join(
    projectRoot,
    'src-tauri',
    'src',
    'features',
    'browser',
    'platform',
    'linux_automation.rs',
  ),
  'utf8',
);
const linuxSurface = readFileSync(
  path.join(
    projectRoot,
    'src-tauri',
    'src',
    'features',
    'browser',
    'platform',
    'linux_surface.rs',
  ),
  'utf8',
);
const browserPaths = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'platform', 'paths.rs'),
  'utf8',
);
const browserDownloads = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'downloads.rs'),
  'utf8',
);
const browserCommands = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'app', 'commands', 'browser.rs'),
  'utf8',
);
const cdpClient = readFileSync(
  path.join(projectRoot, 'src-tauri', 'src', 'features', 'browser', 'cdp.rs'),
  'utf8',
);
const main = readFileSync(path.join(projectRoot, 'src', 'app', 'main.jsx'), 'utf8');
const chatView = readFileSync(
  path.join(projectRoot, 'src', 'features', 'chat', 'ChatView.jsx'),
  'utf8',
);
const composerPopover = readFileSync(
  path.join(projectRoot, 'src', 'components', 'ComposerPopover.jsx'),
  'utf8',
);
const attachmentDropOverlay = readFileSync(
  path.join(projectRoot, 'src', 'features', 'attachments', 'AttachmentDropOverlay.jsx'),
  'utf8',
);
const browserWrapper = readFileSync(
  path.join(
    projectRoot,
    'src-tauri',
    'resources',
    'common',
    'bundle',
    'mcp-servers',
    'browser-wrapper.mjs',
  ),
  'utf8',
);
const defaultCapability = JSON.parse(
  readFileSync(path.join(projectRoot, 'src-tauri', 'capabilities', 'default.json'), 'utf8'),
);

test('IPC capability is granted only to named WebViews and not inherited by child surfaces', () => {
  assert.equal(defaultCapability.windows, undefined);
  assert.deepEqual(defaultCapability.webviews, [
    'main',
    'detached-*',
    'pet',
    'code-reader',
  ]);
});

test('browser presentation renders only the native surface without screenshot streaming', () => {
  assert.match(nativeSurfaceCoordinator, /browser_show_native_surface/);
  // The view drives the one physical surface only through the coordinator;
  // a direct surface command in the view would bypass its ownership and
  // visibility-sequence protocol.
  assert.doesNotMatch(browserView, /browser_(?:show|hide)_native_surface|browser_begin_surface_generation/);
  assert.doesNotMatch(browserView, /listenTauri\(['"]browser:frame/);
  assert.doesNotMatch(browserView, /browser_set_streaming/);
  assert.doesNotMatch(browserView, /data:image\/(?:jpeg|png);base64/);
  assert.doesNotMatch(browserManager, /Page\.(?:start|stop)Screencast/);
  assert.doesNotMatch(browserManager, /browser:frame/);
  assert.doesNotMatch(cdpClient, /Page\.screencastFrame/);
  assert.doesNotMatch(cdpClient, /Page\.screencastFrameAck/);
});

test('Linux child WebView uses a fixed dock overlay and stays hidden on layout failure', () => {
  assert.match(nativePlatform, /#\[cfg\(target_os = "linux"\)\]\s*mod linux_surface;/);
  assert.match(nativePlatform, /linux_surface::attach\(webview\)/);
  assert.match(nativePlatform, /linux_surface::show\(webview, bounds\)/);
  assert.match(nativePlatform, /linux_surface::hide\(webview\)/);
  assert.match(nativePlatform, /linux_surface::prepare\(&main_webview\)/);
  assert.match(nativeHost, /super::attach_native_surface\(&webview\)/);
  assert.match(nativeHost, /super::show_native_surface\(&webview, workspace\.bounds\)/);
  assert.match(nativeHost, /super::hide_native_surface\(&webview\)/);
  assert.match(linuxSurface, /gtk::Overlay::new\(\)/);
  assert.match(linuxSurface, /gtk::Fixed::new\(\)/);
  assert.match(linuxSurface, /overlay\.add_overlay\(&fixed\)/);
  assert.match(linuxSurface, /overlay\.set_overlay_pass_through\(&fixed, true\)/);
  assert.match(linuxSurface, /fixed\.put\(native, 0, 0\)/);
  assert.match(linuxSurface, /fixed\.move_\(native, logical\.x, logical\.y\)/);
  assert.match(linuxSurface, /native\.set_size_request\(logical\.width, logical\.height\)/);
  assert.match(linuxSurface, /let scale = f64::from\(native\.scale_factor\(\)\)/);
  assert.match(
    linuxSurface,
    /native\.hide\(\);[\s\S]{0,360}hide_empty_overlay\(&fixed\);[\s\S]{0,160}Linux native browser surface show failed/,
  );
  assert.match(linuxSurface, /fn hide_empty_overlay\(fixed: &gtk::Fixed\)/);
  assert.match(linuxSurface, /fixed\.show\(\);\s*native\.show\(\)/);
  const installOverlay = linuxSurface.slice(
    linuxSurface.indexOf('fn install_overlay('),
    linuxSurface.indexOf('fn find_overlay_host('),
  );
  assert.doesNotMatch(installOverlay, /fixed\.show\(\)/);
  assert.doesNotMatch(linuxSurface, /\.show_all\(/);
});

test('Windows MCP enables pageId routing and structured targetId output', () => {
  assert.match(
    browserWrapper,
    /\['--page-id-routing', '--experimental-structured-content'\]/,
  );
});

test('CDP liveness probing is asynchronous and every consumer awaits the result', () => {
  assert.match(browserWrapper, /import \{ execFile, spawn \} from 'node:child_process'/);
  assert.doesNotMatch(browserWrapper, /execFileSync/);
  assert.match(browserWrapper, /async function probeCdp\(port, timeoutMs\)/);
  assert.match(browserWrapper, /await probeCdp\(portFile\.port, 1000\)/);
  assert.match(browserWrapper, /await probeCdp\(port, 2_000\)/);
  assert.match(browserWrapper, /void probeCdp\(port, 1000\)[\s\S]{0,100}\.then/);
});

test('native surface failures are explicit and retryable', () => {
  assert.match(browserView, /nativeAvailable === false/);
  assert.match(browserView, /browserNativeUnavailable/);
  assert.match(browserView, /browserRetry/);
  assert.match(browserView, /setSurfaceEpoch/);
});

test('initialized blank document renders as a product new-tab page with native surface paused', () => {
  assert.match(browserView, /const showingNewTab = running && isInternalBlankPageUrl\(url\)/);
  assert.match(browserView, /const \[initialStatusResolved, setInitialStatusResolved\] = useState\(false\)/);
  assert.match(browserView, /const nativeSurfaceReady = shouldShowNativeBrowserSurface\(\{[\s\S]*statusResolved: initialStatusResolved/);
  assert.match(browserView, /const shouldSuspendNativeSurface = !nativeSurfaceReady/);
  assert.match(browserView, /setInitialStatusResolved\(true\)/);
  assert.match(browserView, /data-testid="browser-new-tab-page"/);
  assert.match(browserView, /browserStartBrowsing/);
  assert.match(browserView, /browserStartBrowsingHint/);
  assert.match(browserView, /publishCommittedUrl\(st\.url, requestedSessionId\)/);
  assert.match(browserView, /browserTabLabel\(tab, t\.browserEmptyTab\)/);
  assert.ok(
    browserView.indexOf('{/* Keep tabs above the address bar') < browserView.indexOf('{/* Toolbar */}'),
    'the new-tab strip must be above the navigation address bar',
  );
});

test('normal mode uses one Right Dock switcher for artifact and browser entries', () => {
  assert.match(chatView, /data-testid="chat-right-dock-switcher"/);
  assert.match(chatView, /data-testid=\{`chat-right-dock-option-\$\{id\}`\}/);
  assert.match(chatView, /\{ id: 'artifact-preview', label: artifactsLabel/);
  assert.match(chatView, /\{ id: 'browser', label: browserLabel/);
  assert.match(main, /browserDockAvailable=\{browserDockAvailable\}/);
  assert.match(main, /platformCapabilities\.browserNativeDisplay/);
  assert.match(main, /invokeTauri\('browser_prepare', \{ sessionId: requestedSessionId \}\)/);
  // The lazy browser chunk is prefetched inside the workspace preparation so
  // the fetch hides behind the Rust round-trip instead of the first paint:
  // after the browserActive early-return, before the prepare round-trip.
  // Both anchors occur once in the file, so the two bounded windows pin the
  // ordering inside openBrowserDock without matching unrelated occurrences.
  assert.equal((main.match(/if \(browserActive\) return;/g) || []).length, 1);
  assert.equal((main.match(/invokeTauri\('browser_prepare'/g) || []).length, 1);
  assert.match(main, /if \(browserActive\) return;[\s\S]{0,600}prefetchView\('browser'\)/);
  assert.match(main, /prefetchView\('browser'\)[\s\S]{0,800}invokeTauri\('browser_prepare'/);
  // Exactly two call sites: the dock funnel above and the NAV_PREFETCH entry,
  // through which the mobile navigation funnel (navigateFromScheduledRun)
  // prefetches the browser chunk at tap time like every other navigable view.
  assert.equal((main.match(/prefetchView\('browser'\)/g) || []).length, 2);
  assert.match(main, /browser: \(\) => prefetchView\('browser'\)/);
  assert.match(main, /const \[browserPaneStates, setBrowserPaneStates\] = useState\(\{\}\)/);
  assert.match(main, /browserPaneStateFor\(browserPaneStates, browserSessionId\)/);
  assert.match(main, /rightDockActivePanelId=\{browserDockSelectedPanelId\}/);
  assert.match(main, /onRightDockPanelSelectionChange=\{selectRightDockPanel\}/);
  assert.match(chatView, /panelId="artifact-preview"[\s\S]*visible=\{rightDockActivePanelId !== 'browser'\}/);
  assert.doesNotMatch(main, /data-testid="browser-pane-toggle"/);
  assert.match(browserCommands, /pub async fn browser_prepare/);
  assert.match(browserCommands, /#\[tauri::command\(async\)\]\s+pub fn browser_begin_surface_generation/);
  assert.match(browserCommands, /#\[tauri::command\(async\)\]\s+pub fn browser_hide_native_surface/);
  assert.match(browserCommands, /#\[tauri::command\(async\)\]\s+pub fn browser_hand_back_to_agent/);
  assert.match(browserManager, /pub async fn prepare_for_user/);
  assert.match(nativeHost, /pub fn prepare_unclaimed/);
});

test('native surface suspension is centrally derived for every occlusion path', () => {
  assert.match(main, /const browserSurfaceSuspended = browserResizeActive/);
  assert.match(main, /rightDockState\.activePanelId !== 'browser'/);
  assert.match(main, /rightDockState\.occluded/);
  assert.match(main, /rightDockOcclusionPublications\.length > 0/);
  assert.match(main, /browserDocumentHidden/);
  assert.match(main, /const browserOverlayIntent = \[/);
  assert.match(main, /const browserOverlayOpen = !!publishedBrowserOverlayIntent/);
  assert.match(main, /const browserBlockingLayerOpen = !browserPaneAllowed \|\| browserOverlayOpen/);
  assert.match(
    main,
    /const compactBrowserSurfaceSuspended = browserDocumentHidden[\s\S]{0,120}browserOverlayOpen[\s\S]{0,80}currentView !== 'browser'/,
  );
  assert.match(
    main,
    /isCompactShell && browserActive && currentView === 'browser'[\s\S]{0,280}nativeSurfaceSuspended=\{compactBrowserSurfaceSuspended\}/,
  );
  for (const blocker of [
    'archiveConfirm',
    'searchOverlayOpen',
    'personaEditor',
    'savedConfirm',
    'webAccessOpen',
    'apiKeyGateOpen',
    'bs.pinvouModal',
    'isCompactShell && isSidebarOpen',
    'isCompactShell && mobileMoreOpen',
    // The state name alone appears at every picker touchpoint; only the
    // intent entry suspends the dock, so assert that exact fragment.
    "moveToProjectSession ? 'move-picker' : ''",
    // The rebind confirm dialog is the move picker's sibling and needs its own
    // intent entry (review #463 round-10 T1): with only the state name present
    // the dock stays live under the modal, and in the partial state that modal
    // is the sole retry entry.
    "rebindDraft ? 'rebind' : ''",
  ]) {
    assert.ok(main.includes(blocker), `missing native-surface blocker: ${blocker}`);
  }
  assert.match(main, /document\.addEventListener\('visibilitychange', syncVisibility\)/);
  assert.match(main, /window\.addEventListener\('pagehide', handlePageHide\)/);
  assert.match(main, /onResizeActiveChange=\{setBrowserResizeActive\}/);
  assert.match(main, /data-browser-control-slot="ownership"/);
  assert.match(chatView, /useRightDockOcclusion\(\s*'artifact-fullscreen'/);
  assert.match(chatView, /artifactsFullscreen && artifactFullscreenPublicationReady && createPortal/);
  assert.match(chatView, /panelId="artifact-preview"[\s\S]*visible=\{rightDockActivePanelId !== 'browser'\}[\s\S]*onToggleFullscreen=\{\(\) => setArtifactsFullscreen\(true\)\}/);
  assert.match(chatView, /'voice-asr-setup',[\s\S]{0,120}voiceAsrSetup\.open && canInstallLocalAsr/);
  assert.match(chatView, /voiceAsrSetupPublicationReady && \(\(\) =>/);
  assert.match(composerPopover, /useRightDockOcclusion\(`composer-popover-\$\{popoverId\}`, open\)/);
  assert.match(composerPopover, /if \(!open \|\| !publicationReady\) return null/);
  assert.match(attachmentDropOverlay, /useRightDockOcclusion\(`attachment-drop-\$\{overlayId\}`, active\)/);
  assert.match(attachmentDropOverlay, /if \(active && !publicationReady\) return null/);
  assert.match(browserView, /if \(shouldSuspendNativeSurface\) \{[\s\S]{0,160}claimNativeSurfaceHide/);
  assert.match(nativeSurfaceCoordinator, /const nativeSurfaceCoordinator = \{/);
  assert.match(nativeSurfaceCoordinator, /nativeSurfaceCoordinator\.owner !== owner/);
  assert.match(browserView, /disposed \|\| !ownsNativeSurfaceShow/);
  assert.match(browserView, /let lastShownBoundsKey = ''/);
  assert.match(browserView, /if \(boundsKey === lastShownBoundsKey\) return;/);
  assert.match(browserView, /if \(shown\) lastShownBoundsKey = boundsKey;/);
  assert.match(nativeSurfaceCoordinator, /browser_begin_surface_generation/);
  assert.match(nativeSurfaceCoordinator, /visibilityGeneration/);
  assert.match(nativeSurfaceCoordinator, /visibilitySequence/);
  assert.doesNotMatch(nativeSurfaceCoordinator, /visibilityEpoch|nextNativeSurfaceVisibilityEpoch/);
});

test('occluding UI, task switches, and Right Dock state publish only after native hide ACK', () => {
  assert.match(main, /createNativeSurfaceTransitionGate/);
  assert.match(main, /acquireHide: acquireNativeSurfaceTransitionHide/);
  assert.match(main, /channel: 'right-dock'[\s\S]{0,100}hideMode:/);
  assert.match(
    main,
    /channel: 'session'[\s\S]{0,100}hideMode: 'workspace'[\s\S]{0,80}serialize: true/,
  );
  assert.match(main, /setPublishedBrowserOverlayIntent\(browserOverlayIntent\)/);
  assert.match(main, /browserOverlayPublicationReady && createPortal/);
  assert.match(main, /closeBrowserDock\(selectedSessionId\)/);
  assert.match(nativeSurfaceCoordinator, /export async function acquireNativeSurfaceTransitionHide/);
  assert.match(nativeSurfaceCoordinator, /nativeSurfaceCoordinator\.transitionOwners\.size > 0/);
  assert.match(nativeSurfaceCoordinator, /nativeSurfaceCoordinator\.transitionOwners\.add\(owner\)/);
  assert.match(nativeSurfaceCoordinator, /nativeSurfaceCoordinator\.transitionOwners\.delete\(owner\)/);
  assert.match(nativeSurfaceCoordinator, /const hide = claimNativeSurfaceHide\(owner, sessionId\)/);
  assert.match(nativeSurfaceCoordinator, /await hide/);
  assert.match(nativeSurfaceCoordinator, /retainOnFailure = false/);
  assert.match(nativeSurfaceCoordinator, /createDegradedNativeSurfaceHideLease\(\{/);
  assert.match(nativeSurfaceCoordinator, /isFailedNativeSurfaceHideGenerationCurrent\(\{/);
  assert.match(nativeSurfaceCoordinator, /retryHide: \(\) => claimNativeSurfaceHide\(owner, sessionId\)/);
  assert.doesNotMatch(nativeSurfaceCoordinator, /failedIntentOwner === owner/);
  assert.match(main, /requestBrowserUiCommitAck\(\)\.then/);
  assert.match(main, /useLayoutEffect\(\(\) => \{[\s\S]*?browserUiCommitWaitersRef/);
  assert.match(main, /if \(!browserUiCommitMountedRef\.current\) return Promise\.resolve\(false\)/);
  assert.match(main, /gate\?\.dispose\(\);[\s\S]*?browserUiTransitionGateRef\.current = null/);
  assert.match(
    main,
    /publish: async \(\) => \{[\s\S]*?await publish\(transition\)[\s\S]*?browserTransitionPublishingRef\.current -= 1[\s\S]*?waitForCommit: requestBrowserUiCommitAck/,
  );
  assert.doesNotMatch(main, /startTransition\(/);
  assert.match(main, /browserBridgeSessionTransitionRef/);
  assert.doesNotMatch(main, /browserSessionTransitionPublishingRef/);
  assert.doesNotMatch(main, /browserActiveSessionTransitionIsCurrentRef/);
  assert.match(
    main,
    /bridgeTransition\?\.sessionId !== nextSessionId[\s\S]*?serialize: true/,
  );
});

test('task switches discard stale status and mount a fresh BrowserView instance', () => {
  assert.match(browserView, /const sessionIdRef = useRef\(sessionId\)/);
  assert.match(browserView, /const statusRequestEpochRef = useRef\(0\)/);
  assert.match(browserView, /const tabsRequestEpochRef = useRef\(0\)/);
  assert.match(browserView, /sessionIdRef\.current === requestedSessionId/);
  assert.match(browserView, /st\?\.sessionId !== requestedSessionId/);
  // The browser view is a lazy route: the entry must not statically import it
  // (that would pin the whole pane graph back into the main chunk), and both
  // mounts go through the same React.lazy factory keyed by session.
  assert.match(main, /lazy\(\(\) => VIEW_LOADERS\.browser\(\)/);
  // Any quoted reference to the BrowserView module path from the entry (named,
  // namespace, side-effect or dynamic import, with or without the .jsx
  // extension) would re-pin the pane graph into the entry; the dynamic import
  // lives only in view-loaders.js. The build-time lazy-chunk gate
  // (lazyChunkContracts.browser) is the second net for any other spelling.
  assert.doesNotMatch(main, /['"]\.\.\/features\/browser\/BrowserView(?:\.jsx)?['"]/);
  const allBrowserViews = main.match(/<LazyBrowserView\b/g) || [];
  const keyedBrowserViews = main.match(/<LazyBrowserView\s+[\s\S]{0,100}?key=\{browserSessionId\}/g) || [];
  assert.equal(allBrowserViews.length, 2, 'only the compact and dock BrowserView mounts may exist');
  assert.equal(keyedBrowserViews.length, 2, 'compact and dock BrowserView instances must both be keyed by session');
  assert.match(
    main,
    /\{browserActive \? \(\s*<ViewErrorBoundary t=\{t\} variant="panel">\s*<Suspense fallback=\{null\}>\s*<LazyBrowserView/,
    'dock BrowserView must isolate lazy chunk loading and failures from the app root',
  );
});

test('user takeover is visible, recovers after idle, and supports immediate handoff', () => {
  assert.match(browserView, /listenTauri\('browser:control-changed'/);
  assert.match(browserView, /data-testid="browser-control-owner"/);
  assert.match(browserView, /data-testid="browser-hand-back"/);
  assert.match(browserView, /invokeTauri\('browser_hand_back_to_agent', \{ sessionId \}\)/);
  assert.match(browserView, /createPortal\(ownershipControl, ownershipSlot\)/);
  assert.match(main, /ownershipSlot=\{browserOwnershipSlot\}/);
  assert.match(nativeHost, /const USER_CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs\(3\)/);
  assert.match(nativeHost, /release_user_control_if_idle/);
  assert.match(nativeState, /release_user_control_if_unchanged/);
  assert.match(browserManager, /pub\(crate\) fn release_user_control_if_idle/);
  assert.doesNotMatch(
    nativeHost,
    /lastSignalAt/,
    'page-global deduplication would swallow a real user takeover after an Agent event',
  );
});

test('sessionless browser events fail closed without creating a global compatibility workspace', () => {
  assert.doesNotMatch(main, /__global__/);
  assert.match(main, /const sessionId = event\.payload\?\.sessionId;[\s\S]{0,80}if \(!sessionId\) return;/);
  assert.match(
    main,
    /const browserActive = browserNativeDisplayAvailable\s*&& !!\(browserSessionId && browserSessions\[browserSessionId\]\)/,
  );
  assert.match(browserView, /if \(payload\.sessionId !== sessionId\) return;/);
  assert.doesNotMatch(browserCommands, /session_id: Option<String>/);
  assert.doesNotMatch(browserCommands, /session_id\.as_deref\(\)/);
  assert.doesNotMatch(
    browserCommands,
    /mgr\.(?:stop_for_session|status|navigate|go_back|go_forward|reload|list_tabs|create_tab|close_tab|activate_tab)\(Some\(&session_id\)/,
  );
  assert.doesNotMatch(browserManager, /browser_session_id: Option<&str>/);
  assert.doesNotMatch(browserManager, /pub async fn input_event/);

  const cdpEventLoop = browserManager.slice(
    browserManager.indexOf('async fn run_event_loop'),
    browserManager.indexOf('fn is_allowed_url'),
  );
  assert.doesNotMatch(cdpEventLoop, /app\.emit\("browser:(?:navigation|tabs-changed)"/);
});

test('host requests wake through file events without high-frequency idle polling', () => {
  assert.match(browserManager, /notify::recommended_watcher/);
  const watcherStart = browserManager.indexOf('pub fn spawn_watch');
  const watcherEnd = browserManager.indexOf('async fn reattach_existing', watcherStart);
  const spawnWatch = browserManager.slice(watcherStart, watcherEnd);
  const controlRequest = spawnWatch.indexOf('prepare_requested_native_control_requests');
  const controlPoll = spawnWatch.indexOf('sleep(Duration::from_millis(100))');
  const dataRequest = spawnWatch.indexOf('prepare_requested_native_surfaces(&request_app)');
  const dataPoll = spawnWatch.indexOf('sleep(Duration::from_secs(1))');
  assert.ok(
    controlRequest >= 0 && controlPoll > controlRequest,
    'the lightweight control plane must poll within the operation-heartbeat budget',
  );
  assert.ok(
    dataRequest > controlPoll && dataPoll > dataRequest,
    'the potentially slow data plane must remain on the one-second reconciliation loop',
  );
  assert.equal(
    (spawnWatch.match(/sleep\(Duration::from_millis\(100\)\)/g) || []).length,
    1,
    'high-frequency polling is reserved for the lightweight control plane',
  );
});

test('app automation never starts external Chrome after host failure', () => {
  assert.match(browserManager, /let port = live_port\(\)/);
  assert.doesNotMatch(browserManager, /self\.acquire_or_start_chrome\(\)\.await/);
  assert.match(browserManager, /parse_host_owned_port_json/);
  assert.match(browserManager, /native_surface\.lock\(\)\.owns_port\(port\)/);
});

test('session-scoped browser lookup fails closed without falling back to global CDP', () => {
  const failures = browserManager.match(
    /Native browser workspace for the specified conversation(?: or tab)? does not exist/g,
  ) || [];
  assert.ok(failures.length >= 7, `expected fail-closed guards for scoped operations, got ${failures.length}`);
  assert.match(browserManager, /"restoreError": error/);
  assert.match(browserManager, /"missing": true/);
  assert.match(main, /\(!st\.running && !st\.restoreError\)/);
  assert.match(browserView, /setError\(st\.restoreError \|\| ''\)/);
});

test('post-prepare failure rolls back only the newly created workspace', () => {
  assert.match(browserManager, /fn rollback_new_native_workspace/);
  assert.match(browserManager, /surface\.close_session\(Some\(app\), session_id\)/);
  assert.doesNotMatch(
    browserManager,
    /if !probe_cdp\([\s\S]{0,300}native_surface\.lock\(\)\.close\(/,
  );
});

test('exit events do not wait on the browser lock and always clean coordination files', () => {
  const start = browserManager.indexOf('pub fn shutdown_on_exit');
  const end = browserManager.indexOf('pub async fn status', start);
  assert.ok(start >= 0 && end > start, 'shutdown_on_exit body must remain discoverable');
  const shutdown = browserManager.slice(start, end);

  const persistenceTry = shutdown.indexOf('persistence_io.try_lock()');
  const nativeTry = shutdown.indexOf('native_surface.try_lock()');
  assert.ok(
    persistenceTry >= 0 && nativeTry > persistenceTry,
    'exit must preserve persistence_io -> native_surface lock order without waiting',
  );
  assert.doesNotMatch(
    shutdown,
    /self\.[a-z_]+\.lock\(\)/,
    'the Tauri exit thread must not block on any BrowserManager lock',
  );
  assert.doesNotMatch(shutdown, /\breturn\s*;/, 'busy-lock paths must still reach coordination cleanup');

  const portCleanup = [...shutdown.matchAll(/remove_file\(paths::browser_cdp_port_json\(\)\)/g)];
  const hostCleanup = [...shutdown.matchAll(/clear_host_request_files\(\)/g)];
  assert.equal(portCleanup.length, 1, 'port cleanup must have one unconditional exit path');
  assert.equal(hostCleanup.length, 1, 'host-request cleanup must have one unconditional exit path');
  assert.ok(
    portCleanup[0].index > shutdown.indexOf('self.inner.try_lock()')
      && hostCleanup[0].index > portCleanup[0].index,
    'coordination cleanup must run after the best-effort in-memory cleanup branch',
  );

  const exitStart = tauriApp.indexOf('tauri::RunEvent::Exit =>');
  const exitEnd = tauriApp.indexOf('tauri::RunEvent::Resumed', exitStart);
  assert.ok(exitStart >= 0 && exitEnd > exitStart, 'Tauri exit handler must remain discoverable');
  const exitHandler = tauriApp.slice(exitStart, exitEnd);
  assert.match(
    exitHandler,
    /browser\.shutdown_on_exit\(\)/,
    'the inlined exit branch must keep the nonblocking browser shutdown',
  );
  assert.doesNotMatch(
    exitHandler,
    /mgr\.stop\(\)\.await/,
    'exit fallback must not delete restore data after a busy preserving shutdown',
  );
});

test('navigation ACK confirms dispatch only and page state verifies loading', () => {
  assert.doesNotMatch(browserManager, /Opened page:/);
  assert.doesNotMatch(browserManager, /Navigation requested:/);
  const acknowledgements = browserManager.match(/page load is not verified/g) || [];
  assert.equal(acknowledgements.length, 3);
  assert.match(browserManager, /"navigationDispatched": true/);
  assert.match(browserManager, /"loadVerified": false/);
  assert.match(browserManager, /Call take_snapshot or list_pages to verify/);
});

test('status and persistence prefer host-committed URL and recover only from valid live URL', () => {
  assert.match(nativeState, /last_known_url: Arc<parking_lot::RwLock<String>>/);
  assert.match(nativeState, /pub\(super\) fn remember_url/);
  const sessionState = nativeHost.slice(
    nativeHost.indexOf('pub fn session_state'),
    nativeHost.indexOf('pub fn tab_token_for_page_id'),
  );
  const persistence = nativeHost.slice(
    nativeHost.indexOf('pub fn persist_restore_workspace'),
    nativeHost.indexOf('pub fn persist_all_restore'),
  );
  assert.match(sessionState, /resolve_surface_url\(entry, Some\(&webview\)\)/);
  assert.match(persistence, /resolve_surface_url\(entry, Some\(&webview\)\)\?/);
  assert.doesNotMatch(sessionState, /\.url\(\)\.ok\(\)\?/);
  assert.match(nativeHost, /Browser tab has no recoverable top-level URL/);

  const resolver = nativeHost.slice(
    nativeHost.indexOf('fn resolve_surface_url_value'),
    nativeHost.indexOf('fn has_internal_marker_for_token'),
  );
  assert.ok(
    resolver.indexOf('if let Some(fallback) = fallback') <
      resolver.lastIndexOf('if let Some(url) = live_url'),
    'a valid host-owned Finished commit must win over every sampled WebView URL',
  );
  assert.match(resolver, /has_internal_marker/);
  assert.match(resolver, /is_browser_core_binding_url/);
  assert.match(resolver, /if url == "about:blank"/);
  assert.match(resolver, /entry\.remember_url\(&url\)/);
  assert.match(nativeHost, /pinvou-location-change/);
  assert.match(nativeHost, /location_change_signal_nonce/);
  assert.match(nativeHost, /signalLocationChange/);
  assert.match(nativeState, /last_known_title/);
  assert.match(nativeHost, /entry\.title_for_url\(&url\)/);
});

test('app restart rebuilds page identities from URL inventory and restores the dock entry', () => {
  assert.match(browserPaths, /browser_workspace_restore_json/);
  const pageIdAllocator = nativeHost.slice(
    nativeHost.indexOf('const MAX_SAFE_PAGE_ID'),
    nativeHost.indexOf('#[derive(Debug, Deserialize)]'),
  );
  assert.match(pageIdAllocator, /NATIVE_PAGE_ID_INCARNATION/);
  assert.match(pageIdAllocator, /rand::random::<u64>/);
  assert.match(pageIdAllocator, /NATIVE_PAGE_ID_SEQUENCE_BITS/);
  assert.match(pageIdAllocator, /page_id <= MAX_SAFE_PAGE_ID/);
  assert.doesNotMatch(pageIdAllocator, /std::process::id/);
  assert.match(browserManager, /restore_saved_workspace\(browser_session_id\)\.await/);
  assert.match(browserManager, /prepare_restored_surface/);
  assert.match(browserManager, /discover_native_target\(port, tab_token\)/);
  assert.match(browserManager, /"browser:activated"[\s\S]{0,120}"restored": true/);
  assert.match(browserManager, /persist_all_restore/);
  assert.match(browserManager, /close_preserving_restore/);
  assert.match(browserManager, /delete_restore_workspace\(browser_session_id\)/);
  assert.match(nativeHost, /atomic_write_private_anchored\(path, &encoded\)/);
  const restoreWriter = nativeHost.slice(
    nativeHost.indexOf('fn write_restore_workspace_file'),
    nativeHost.indexOf('fn remove_workspace_state_file'),
  );
  assert.doesNotMatch(restoreWriter, /create_dir_all|make_private_dir/);
  assert.doesNotMatch(restoreWriter, /target_id|lease|session_token|tab_token/);
  assert.match(nativeState, /NativeControlOwner \{[\s\S]{0,120}Unclaimed/);
  assert.match(nativeHost, /WorkspaceControl::new\(1, NativeControlOwner::Unclaimed\)/);
  assert.doesNotMatch(
    browserManager.slice(
      browserManager.indexOf('async fn restore_saved_workspace'),
      browserManager.indexOf('async fn restore_saved_workspace_releasing_start_lock'),
    ),
    /\.activate_tab\(/,
  );
  assert.match(browserView, /controlOwner === 'unclaimed'/);
  const sessionStop = browserManager.slice(
    browserManager.indexOf('pub async fn stop_for_session'),
    browserManager.indexOf('pub async fn delete_for_session'),
  );
  assert.ok(
    sessionStop.indexOf('delete_restore_workspace(browser_session_id)?')
      < sessionStop.indexOf('close_session_preserving_restore'),
    'stop must durably remove the restore point before irreversible WebView close',
  );
  assert.ok(
    sessionStop.indexOf('let mut surface = self.native_surface.lock();')
      < sessionStop.lastIndexOf('delete_restore_workspace(browser_session_id)?'),
    'stop must lock native mutations before deleting the restore point so UI writes cannot resurrect it',
  );
  assert.doesNotMatch(
    sessionStop,
    /write_restore_workspace/,
    'partial close must not resurrect the complete pre-close manifest',
  );
  const closeSession = nativeHost.slice(
    nativeHost.indexOf('fn close_session_impl'),
    nativeHost.indexOf('fn close_staged_for_session'),
  );
  assert.match(
    closeSession,
    /workspace\.tabs\.iter\(\)\.any\(SurfaceEntry::is_published\)[\s\S]{0,220}persist_restore_workspace\(app, session_id\)/,
    'published partial-close survivors must become the new restore truth',
  );
  assert.match(
    closeSession,
    /if workspace_empty[\s\S]{0,700}if delete_restore[\s\S]{0,180}remove_restore_file/,
    'a fully closed workspace must delete its restore point',
  );
  const closeReconcile = nativeHost.slice(
    nativeHost.indexOf('fn reconcile_workspace_close'),
    nativeHost.indexOf('fn reconcile_staged_close'),
  );
  assert.match(
    closeReconcile,
    /Ok\(\(\)\)[\s\S]{0,180}remove_tab_from_workspace[\s\S]{0,120}Err\(error\) => errors\.push/,
    'irreversible close must remove successful entries and retain only failed survivors',
  );
});

test('Agent new tab publishes lease CAS only after target discovery and initial navigation', () => {
  assert.match(nativeHost, /staged_tabs: HashMap/);
  assert.match(nativeHost, /webview[\s\S]{0,120}\.navigate\(requested_url\)/);
  assert.match(nativeHost, /commit_agent_mutation\([\s\S]{0,1000}workspace\.tabs\.insert/);
  assert.match(nativeHost, /staged_publication\.store\(true/);
  assert.match(nativeHost, /created_at_revision/);
  assert.match(nativeHost, /commit_agent_generation_rollback/);
  assert.doesNotMatch(browserManager, /create_tab_for_agent\([\s\S]{0,900}navigate_tab_after_bind/);
});

test('BrowserCore tab commits marker, WebDriver bind, initial navigation, then publication', () => {
  const resolver = browserManager.slice(
    browserManager.indexOf('async fn bind_staged_native_target'),
    browserManager.indexOf('fn rollback_staged_agent_tab'),
  );
  assert.match(
    resolver,
    /if platform::browser_core_available\(\)[\s\S]{0,900}bind_browser_core_webview\(&webview\)\.await\?[\s\S]{0,180}native:\{tab_token\}/,
  );
  const browserCoreBranch = resolver.slice(0, resolver.indexOf('let port = live_port()'));
  assert.doesNotMatch(browserCoreBranch, /live_port|discover_native_target|owns_port/);

  const coreNewPage = browserManager.slice(
    browserManager.indexOf('if tool_name == "new_page"'),
    browserManager.indexOf('let page_id_value = arguments'),
  );
  const createIndex = coreNewPage.indexOf('create_tab_for_agent(');
  const bindIndex = coreNewPage.indexOf('bind_staged_native_target(', createIndex);
  const commitIndex = coreNewPage.indexOf('commit_created_tab_for_agent(', bindIndex);
  assert.ok(
    createIndex >= 0 && createIndex < bindIndex && bindIndex < commitIndex,
    'BrowserCore new tab must create a marker, bind the native target, then publish',
  );
  assert.doesNotMatch(coreNewPage, /commit_created_tab_for_agent\([\s\S]{0,900}bind_browser_core_webview/);

  const userCreate = browserManager.slice(
    browserManager.indexOf('async fn create_native_bound_tab'),
    browserManager.indexOf('pub async fn create_tab'),
  );
  assert.match(
    userCreate,
    /\{HOST_BLANK_MARKER_TAB_PREFIX\}\{tab_token\}[\s\S]{0,900}bind_staged_native_target\([\s\S]{0,900}bind_target\([\s\S]{0,900}if from_popup \{[\s\S]{0,500}stage_popup_without_publication\([\s\S]{0,500}\} else \{\s*self\.native_surface\.lock\(\)\.navigate_tab_after_bind\(/,
  );
  assert.match(nativeHost, /staged_user_tabs: HashMap/);
  assert.match(nativeHost, /requires_automation_binding[\s\S]{0,240}capabilities\(\)\.agent_automation/);
  assert.match(nativeHost, /candidate\.publish\(\)/);
});

test('user popups stay hidden until a page commit or a download settles', () => {
  // A direct file download never commits (PageLoadEvent::Started maps to
  // didCommitNavigation / ContentLoading / LoadEvent::Committed on the three
  // engines, none of which fire for a navigation converted to a download), so
  // a download popup must never adopt a visible tab: it streams inside the
  // hidden staged surface and the surface closes when the transfer settles.
  assert.match(nativeHost, /staged_popup_tabs: HashMap<\(String, String\), StagedPopup>/);
  assert.match(nativeHost, /const MAX_STAGED_POPUPS: usize = 8;/);
  assert.match(nativeHost, /const STAGED_POPUP_VERDICT_TIMEOUT: Duration = Duration::from_secs\(15\);/);
  const stagePopup = nativeHost.match(
    /pub fn stage_popup_without_publication\([\s\S]*?\n {4}\}\n/,
  );
  assert.ok(stagePopup, 'host stages user popups without publication');
  assert.match(stagePopup[0], /entry\.begin_external_navigation\(true\)/);
  assert.match(stagePopup[0], /self\.staged_popup_tabs\.len\(\) >= MAX_STAGED_POPUPS/);
  // The staging insert is the feature's central state transition: without
  // it nothing ever publishes and the cap counts nothing, and no Rust unit
  // test can catch its deletion (the unit tests manipulate the map
  // directly), so pin the insert itself.
  assert.match(stagePopup[0], /self\.staged_popup_tabs\.insert\(\s*staged_key,\s*StagedPopup \{/);
  // Round-2 review (J P2, round two — Requested-before-stamp): the
  // generation is RESERVED before the navigation is exposed to the engine.
  // webview.navigate proxies to the UI thread, so this popup's own download
  // Requested can fire while the worker is still between navigate and the
  // record insert; a watermark captured there must already cover this
  // popup, or the deferred mark rejects the record its own event belongs
  // to and the watchdog publishes the blank visible tab.
  const reserveAt = stagePopup[0].indexOf(
    'NEXT_STAGED_POPUP_GENERATION.fetch_add(1, Ordering::Relaxed) + 1',
  );
  const navigateAt = stagePopup[0].indexOf('webview.navigate(target_url)');
  const insertAt = stagePopup[0].indexOf('self.staged_popup_tabs.insert(');
  assert.ok(
    reserveAt !== -1 &&
      navigateAt !== -1 &&
      insertAt !== -1 &&
      reserveAt < navigateAt &&
      navigateAt < insertAt,
    'the staging generation is reserved before navigation and recorded at insert (a Requested fired mid-navigation must already be covered by the delegate watermark)',
  );
  // Verdict watchdog: a popup without a verdict still becomes a plain tab
  // after the bound (the pre-deferral behavior).
  assert.match(stagePopup[0], /tokio::time::sleep\(STAGED_POPUP_VERDICT_TIMEOUT\)/);
  assert.match(stagePopup[0], /publish_staged_popup_tab_if_page/);
  // The staging cap is denied loudly: the click surfaces the same
  // blocked-navigation notice as an untrackable URL instead of doing
  // nothing.
  assert.match(stagePopup[0], /browser:navigation-blocked/);
  assert.match(stagePopup[0], /Too many page windows are still resolving/);
  // ...and the denial actually refuses the popup (Err so the caller rolls
  // the staged tab back) instead of staging it anyway.
  assert.match(stagePopup[0], /return Err\("Too many page windows are still resolving"\.to_string\(\)\);\s*\}/);
  // A hidden popup must not emit tabs-changed from staging — the deferred
  // publication owns the only user-visible signal for it.
  const boundTab = browserManager.match(
    /async fn create_native_bound_tab\(([\s\S]*?)\n {4}\}\n/,
  );
  assert.ok(boundTab, 'native bound tab create exists');
  assert.match(boundTab[0], /if !from_popup \{\s*let _ = app\.emit\(\s*"browser:tabs-changed",/);
  // Publication requires a page verdict: a download-claimed popup never
  // publishes, and the shared publication block drops every staging record.
  assert.match(nativeHost, /pub fn publish_staged_popup_tab_if_page\(/);
  const publishPopup = nativeHost.match(/pub fn publish_staged_popup_tab_if_page\(([\s\S]*?)\n {4}\}\n/);
  assert.match(publishPopup[0], /popup\.hosting_download\)/);
  assert.match(nativeHost, /fn publish_staged_user_tab\(/);
  const publishShared = nativeHost.slice(
    nativeHost.indexOf('fn publish_staged_user_tab('),
    nativeHost.indexOf('pub fn stage_popup_without_publication('),
  );
  assert.match(publishShared, /self\.staged_tabs\.remove\(&staged_key\);\s*self\.staged_user_tabs\.remove\(&staged_key\);\s*self\.staged_popup_tabs\.remove\(&staged_key\);/);
  assert.match(publishShared, /workspace\.tabs\.insert\(entry\.clone\(\)\)\?/);
  // A page popup publishes on its first real commit, off the delegate thread.
  const startedPin = nativeHost.match(
    /PageLoadEvent::Started \{[\s\S]{0,3600}?publish_staged_popup_tab_if_page\(/,
  );
  assert.ok(startedPin, 'page commit publishes staged popups');
  // The tab's own creation marker canonicalizes to about:blank and commits
  // while the create flow is still binding; it is not a page verdict and
  // must never race the staging insert into an early publication. Marker
  // identity is read from the canonicalized started URL — the raw-payload
  // marker check stays banned in this handler.
  assert.match(
    nativeHost,
    /if started_url != "about:blank"\s*&& !committed_navigation_publication\s*\.load\(std::sync::atomic::Ordering::SeqCst\)\s*\{\s*let popup_app = committed_navigation_app\.clone\(\);/,
  );
  // The verdict guard keeps its place after the generation bookkeeping:
  // observe_started must run for every commit (the marker's included) even
  // though a marker commit never publishes.
  assert.match(
    nativeHost,
    /\.observe_started\(&started_url\);[\s\S]{0,1700}if started_url != "about:blank"\s*&& !committed_navigation_publication/,
  );
  // Download admission marks the popup so its watchdog can never publish a
  // visible tab around a streaming transfer; settlement closes the surface.
  // A label that names a registered browser page is authoritative and never
  // falls through to URL matching (a published tab's download must not claim
  // an unrelated same-URL popup); only events with no webview identity at all
  // (Linux's context-level handler) match by URL, and then only inside the
  // download's attributed session.
  assert.match(nativeHost, /pub fn note_staged_popup_download\(/);
  assert.match(nativeHost, /pub fn settle_staged_popup_download\(/);
  const settlePopupWrapper = nativeHost.match(
    /pub fn settle_staged_popup_download\(([\s\S]*?)\n {4}\}\n/,
  );
  assert.ok(settlePopupWrapper, 'popup settlement wrapper exists');
  assert.match(settlePopupWrapper[0], /settle_staged_popup_download_with\(/);
  assert.match(settlePopupWrapper[0], /downloads\.as_ref\(\)\.map\(\|downloads\| &\*\*downloads\)/);
  const popupKeys = nativeHost.match(
    /fn staged_popup_keys_for_download\(([\s\S]*?)\n\}\n/,
  );
  assert.ok(popupKeys, 'download popup matching exists');
  assert.match(popupKeys[0], /if let Some\(label\) = label \{\s*let mut by_label[\s\S]*?by_label\.sort\(\);\s*return by_label;\s*\}/);
  // The label branch must stay authoritative: no emptiness gate may fall
  // through to URL matching for events that name a real webview.
  assert.doesNotMatch(popupKeys[0], /if !by_label\.is_empty\(\)/);
  assert.match(
    popupKeys[0],
    /session\.is_none_or\(\|session\| key\.0 == session\)/,
  );
  assert.match(
    browserManager,
    /pub\(crate\) fn note_staged_popup_download\(\s*&self,\s*label: Option<&str>,\s*session: Option<&str>,\s*url: &str,\s*max_generation: u64,\s*\) -> bool \{\s*self\.native_surface\s*\.lock\(\)\s*\.note_staged_popup_download\(label, session, url, max_generation\)\s*\}/,
  );
  // Round-2 review (J P2, generation fence): a deferred Requested mark may
  // run after its own popup settled; a same-URL popup staged since the
  // event carries a NEWER staging generation and must never be claimed —
  // no Finished will ever release it and its watchdog would refuse
  // publication until session close. The delegate reads the lock-free
  // generation watermark (an atomic load, not the surface lock) at event
  // time; the mark claims only records staged at or below it.
  assert.match(nativeHost, /static NEXT_STAGED_POPUP_GENERATION: AtomicU64 = AtomicU64::new\(0\);/);
  assert.match(
    nativeHost,
    /let popup_generation = NEXT_STAGED_POPUP_GENERATION\.load\(Ordering::Relaxed\);\s*tauri::async_runtime::spawn/,
  );
  assert.match(
    nativeHost,
    /if popup\.staged_generation <= max_generation \{\s*popup\.hosting_download = true;\s*matched_any = true;\s*\}/,
  );
  assert.match(
    nativeHost,
    /staged_generation: NEXT_STAGED_POPUP_GENERATION\s*\.fetch_add\(1, Ordering::Relaxed\)\s*\+ 1,/,
  );
  // A failed deferred publication is compensated like the synchronous
  // create path (close the hidden surface, drop the staging records) — the
  // watchdog is one-shot, so nothing else would ever clean it up. The
  // surface guard is scoped so the rollback can re-enter the lock, and the
  // compensation is gated: a racing verdict that already published the
  // popup must not be rolled back over (that would close the user's
  // visible tab), and a claimed download's surface belongs to its
  // settlement.
  const publishManager = browserManager.match(
    /pub\(crate\) fn publish_staged_popup_tab_if_page\(([\s\S]*?)\n {4}\}\n/,
  );
  assert.ok(publishManager, 'manager publishes staged popups');
  assert.match(publishManager[0], /let verdict = \{\s*let mut surface = self\.native_surface\.lock\(\);/);
  assert.match(publishManager[0], /Failed to publish page popup after commit/);
  assert.match(publishManager[0], /rollback_staged_popup_publish_failure\(\s*app,\s*browser_session_id,\s*tab_token,?\s*\)/);
  // The deferred publication owns the only user-visible signal for a page
  // popup: its success arm must emit browser:tabs-changed, or the popup
  // stays off the frontend tab list until an unrelated tabs event.
  assert.match(
    publishManager[0],
    /Ok\(true\) => \{\s*if let Some\(app\) = app \{\s*let _ = app\.emit\(\s*"browser:tabs-changed",\s*json!\(\{ "sessionId": browser_session_id, "tab": tab_token \}\),\s*\);\s*\}\s*true\s*\}/,
  );
  const settlePopup = nativeHost.match(
    /fn settle_staged_popup_download_with\(([\s\S]*?)\n {4}\}\n/,
  );
  assert.ok(settlePopup, 'popup settlement seam exists');
  // A claimed popup settles before an unclaimed same-URL sibling, and the
  // settled URL releases the sibling claims — but only once none of its
  // transfers still stream: two genuine same-URL downloads on Linux are
  // marked wholesale, and releasing a sibling while its own transfer
  // streams would let its watchdog publish a visible tab around the
  // streaming transfer. The release loop stays before the surface close.
  assert.match(settlePopup[0], /claimed\(b\)\.cmp\(&claimed\(a\)\)\.then_with\(\|\| a\.cmp\(b\)\)/);
  assert.match(settlePopup[0], /if release_siblings \{\s*for sibling in matched\.iter\(\)\.skip\(1\)\s*\{\s*if let Some\(popup\) = self\.staged_popup_tabs\.get_mut\(sibling\)\s*\{\s*popup\.hosting_download = false;\s*\}\s*\}\s*\}/);
  assert.match(settlePopup[0], /if release_siblings \{[\s\S]*?popup\.hosting_download = false;[\s\S]*?match close_entry\(&entry\.label\)/);
  // The dangling popup record of an invariant breach is dropped instead of
  // blocking the staging cap forever, and an uncloseable surface is
  // quarantined after its records are spent.
  assert.match(settlePopup[0], /staged_tabs\.get\(&key\)\.cloned\(\) else \{[\s\S]*?self\.staged_popup_tabs\.remove\(&key\);\s*return false;\s*\};/);
  assert.match(settlePopup[0], /self\.quarantined_tabs\.insert\(key, entry\);\s*true\s*\}\s*\}\s*\}/);
  // A settled popup tears down only after a confirmed close. Its own
  // pathless vote is marked settlement-pending synchronously when Finished
  // arrives, so the shared tab-surface teardown reports only the page's
  // other in-flight transfers lost instead of double-releasing that seat.
  const settleClose = settlePopup[0].indexOf('match close_entry(&entry.label)');
  const settleForget = settlePopup[0].indexOf(
    'forget_settled_download_popup_surface_with(app, downloads, &entry.label);',
  );
  assert.ok(settleClose >= 0 && settleForget > settleClose, 'teardown follows confirmed close');
  assert.doesNotMatch(settlePopup[0], /forget_tab_surface\(|forget_settled_download_popup_surface\(|reports_lost\(|unregister_page\(/);
  // The settled-popup and closed-tab teardowns share unregister_tab_surface
  // and one loss-aware helper; the helper bodies are pinned too so moving
  // reports_lost into a new wrapper cannot bypass the seam pins.
  const settledForgetWrapper = nativeHost.match(
    /fn forget_settled_download_popup_surface\(app: Option<&tauri::AppHandle>, label: &str\) \{([\s\S]*?)\n\}/,
  );
  assert.ok(settledForgetWrapper, 'settled popup teardown wrapper exists');
  assert.match(settledForgetWrapper[0], /forget_settled_download_popup_surface_with\(/);
  const settledForgetHelper = nativeHost.match(
    /fn forget_settled_download_popup_surface_with\(([\s\S]*?)\n\}/,
  );
  assert.ok(settledForgetHelper, 'settled popup teardown seam exists');
  assert.match(settledForgetHelper[0], /forget_tab_surface_with\(app, downloads, label\);/);
  assert.doesNotMatch(settledForgetHelper[0], /reports_lost\(|unregister_page\(/);
  const tabForgetHelper = nativeHost.match(
    /fn forget_tab_surface_with\(([\s\S]*?)\n\}/,
  );
  assert.ok(tabForgetHelper, 'closed-tab teardown seam exists');
  assert.match(tabForgetHelper[0], /downloads\.reports_lost\(app, &page\);/);
  assert.match(tabForgetHelper[0], /unregister_tab_surface\(downloads, label\);/);
  const unregisterSurface = nativeHost.match(
    /fn unregister_tab_surface\(downloads: Option<&super::super::BrowserDownloads>, label: &str\) \{([\s\S]*?)\n\}/,
  );
  assert.ok(unregisterSurface, 'shared surface unregistration exists');
  assert.match(unregisterSurface[0], /super::unregister_browser_core_webview_binding\(label\);/);
  assert.match(unregisterSurface[0], /downloads\.unregister_page\(label\);/);
});

test('every browser/mod.rs blank-tab marker references the shared const, never a hand-typed literal', () => {
  // Round-2 review minor: only create_native_bound_tab was const-by-name
  // pinned; handle_hosted_browser_request and create_agent_popup_tab could
  // revert to hand-typed literals (plus a typo) with every test green. All
  // three production sites must go through HOST_BLANK_MARKER_TAB_PREFIX, and
  // no production line may hand-type the value (the mod.rs literal below
  // belongs to this file's test module).
  const uses = [...browserManager.matchAll(/\{HOST_BLANK_MARKER_TAB_PREFIX\}/g)].length;
  assert.equal(
    uses,
    3,
    'browser/mod.rs blank-tab markers must all reference the shared platform const',
  );
  for (const fn of [
    'handle_hosted_browser_request',
    'create_agent_popup_tab',
    'async fn create_native_bound_tab',
  ]) {
    assert.ok(browserManager.includes(fn), `${fn} must exist`);
  }
  const production = browserManager.slice(0, browserManager.lastIndexOf('#[cfg(test)]'));
  assert.doesNotMatch(
    production,
    /about:blank#pinvou-tab-/,
    'the blank-tab marker value must stay single-sourced in the platform constant',
  );
  // Round-8 review minor: host.rs's two blank-tab CONSTRUCTION sites (the
  // workspace-restore arm and marked_blank_url) are const-bound like mod.rs.
  // The one remaining hand-typed occurrence in host.rs production is the
  // comparison inside the generated bootstrap JS raw string (it also names
  // the session marker), which host.rs's own unit tests value-pin.
  const hostProduction = nativeHost.slice(0, nativeHost.lastIndexOf('#[cfg(test)]'));
  const hostConstUses = [...hostProduction.matchAll(/\{HOST_BLANK_MARKER_TAB_PREFIX\}/g)].length;
  assert.equal(
    hostConstUses,
    2,
    'host.rs blank-tab constructions must reference the shared platform const',
  );
  const hostHandTyped = [...hostProduction.matchAll(/about:blank#pinvou-tab-/g)].length;
  assert.equal(
    hostHandTyped,
    1,
    'the bootstrap JS comparison is the only hand-typed marker allowed in host.rs production',
  );
});

test('Linux WebDriver safely rebinds with a host marker without injecting remote-page identity', () => {
  assert.match(nativePlatform, /register_browser_core_webview_binding/);
  assert.match(
    nativeHost,
    /register_browser_core_webview_binding\(\s*&label,\s*tab_token,\s*&control,\s*&user_navigation,\s*has_internal_marker_for_token\(url,\s*tab_token\),\s*\)/,
  );
  const registration = linuxAutomation.slice(
    linuxAutomation.indexOf('pub(super) fn register_webview_binding'),
    linuxAutomation.indexOf('pub(super) fn unregister_webview_binding'),
  );
  assert.doesNotMatch(registration, /globalThis|Object\.defineProperty|BINDING_NONCE_PROPERTY/);
  assert.match(registration, /tab_token: &str/);
  assert.match(registration, /Arc::downgrade\(control\)/);
  assert.match(linuxAutomation, /control: Weak<WorkspaceControl>/);
  const marker = linuxAutomation.slice(
    linuxAutomation.indexOf('fn binding_marker_url'),
    linuxAutomation.indexOf('pub(super) async fn wait_until_ready'),
  );
  assert.match(marker, /BINDING_MARKER_PREFIX/);
  // The literal value is owned by the shared platform constant; the local name is an alias of it.
  assert.match(nativePlatform, /HOST_BLANK_MARKER_WEBDRIVER_BIND_PREFIX: &str =\n\s*"about:blank#pinvou-webdriver-bind-";/);
  assert.match(linuxAutomation, /BINDING_MARKER_PREFIX: &str = super::HOST_BLANK_MARKER_WEBDRIVER_BIND_PREFIX;/);
  assert.match(
    linuxAutomation,
    /dispatch_guarded_binding_navigation\(\s*webview,\s*&label,\s*authorization,\s*None,\s*move \|webview\|[\s\S]{0,700}webview\.navigate\(marker_url\)/,
  );
  assert.match(linuxAutomation, /locate_binding_marker_locked/);
  assert.match(
    linuxAutomation,
    /dispatch_guarded_binding_navigation\(\s*webview,\s*&label,\s*authorization,\s*Some\(&binding_generation\),\s*move \|webview\|[\s\S]{0,700}webview\.navigate\(restore_url\)/,
  );
  const guardedDispatch = linuxAutomation.slice(
    linuxAutomation.indexOf('fn dispatch_guarded_binding_navigation'),
    linuxAutomation.indexOf('fn ready_session_for_live_process'),
  );
  assert.match(linuxAutomation, /fn validate_binding_navigation_generation[\s\S]{0,900}navigation_state\.navigation_admission_busy\(\)/);
  assert.match(guardedDispatch, /let mut navigation_state = navigation\.lock\(\)/);
  assert.match(guardedDispatch, /binding_registration_matches\(label, &generation\)/);
  assert.match(
    guardedDispatch,
    /control[\s\S]{0,160}\.dispatch_if_agent_authorized\(authorization, dispatch_with_navigation\)/,
  );
  assert.match(linuxAutomation, /active_binding_nonce: Option<String>/);
  // The marker-window semantics are enforced by active_binding_nonce (armed on
  // rotation, cleared on restore/foreign navigation in classify_binding_navigation);
  // no separate "marker seen" flag is tracked.
  assert.match(linuxAutomation, /registered_host_bootstrap: bool/);
  assert.match(linuxAutomation, /host_bootstrap_pending: bool/);
  assert.match(linuxAutomation, /host_bootstrap_settled: Arc<tokio::sync::Notify>/);
  assert.match(
    linuxAutomation,
    /fn classify_binding_navigation[\s\S]{0,900}strip_prefix\(BINDING_MARKER_PREFIX\)/,
  );
  const classifyBinding = linuxAutomation.slice(
    linuxAutomation.indexOf('pub(super) fn classify_binding_navigation'),
    linuxAutomation.indexOf('fn arm_binding_restore_url'),
  );
  assert.match(
    classifyBinding,
    /active_binding_restore_url[\s\S]{0,360}return true;[\s\S]{0,420}binding\.active_binding_nonce = None;[\s\S]{0,180}\bfalse\s*}/,
  );
  assert.doesNotMatch(
    linuxAutomation,
    /is_pre_binding_page_load|active_binding_original_is_host_bootstrap/,
  );

  const bootstrapSettle = linuxAutomation.slice(
    linuxAutomation.indexOf('pub(super) fn settle_host_bootstrap_page_load'),
    linuxAutomation.indexOf('async fn wait_for_host_bootstrap_and_rotate'),
  );
  assert.match(
    bootstrapSettle,
    /registered_host_bootstrap[\s\S]{0,180}host_bootstrap_pending[\s\S]{0,180}!payload_exact && !live_exact/,
  );

  const bootstrapWait = linuxAutomation.slice(
    linuxAutomation.indexOf('async fn wait_for_host_bootstrap_and_rotate'),
    linuxAutomation.indexOf('fn fresh_binding_nonce'),
  );
  assert.match(
    bootstrapWait,
    /binding\.nonce != expected_registration_nonce[\s\S]{0,360}binding\.host_bootstrap_pending[\s\S]{0,360}if !pending[\s\S]{0,260}rotate_binding_nonce_locked/,
  );
  assert.match(bootstrapWait, /host_bootstrap_settled[\s\S]{0,120}notified_owned\(\)/);
  assert.match(bootstrapWait, /timeout_at\(deadline, notification\)/);
  assert.match(bootstrapWait, /browser\/webkit-host-bootstrap-settle-timeout/);

  const selectWebview = linuxAutomation.slice(
    linuxAutomation.indexOf('async fn select_webview_locked'),
    linuxAutomation.indexOf('async fn element_for_uid_locked'),
  );
  assert.match(
    selectWebview,
    /let expected_nonce =[\s\S]{0,120}wait_for_host_bootstrap_and_rotate\(&label, &registration_nonce\)\.await\?/,
  );
  assert.doesNotMatch(
    selectWebview,
    /wait_for_host_bootstrap_and_rotate[\s\S]{0,240}rotate_binding_nonce_if_current/,
  );

  const finishIndex = nativeHost.indexOf(
    'committed_user_navigation.lock().finish(&committed_url)',
  );
  const settleIndex = nativeHost.indexOf(
    'super::settle_browser_core_host_bootstrap(',
    finishIndex,
  );
  assert.ok(
    finishIndex >= 0 && settleIndex > finishIndex,
    'only a Finished callback accepted as Current may release the bootstrap barrier',
  );
  assert.match(
    nativeHost,
    /let binding_marker = super::classify_browser_core_binding_navigation/,
  );
  assert.match(nativeHost, /if binding_marker \{\s*return true;/);
  assert.doesNotMatch(
    linuxAutomation,
    /BINDING_NONCE_PROPERTY|binding_challenge_script|current_binding_nonce_locked/,
  );
  assert.doesNotMatch(marker, /session_id|session_token|tab_token|target_id|authorization|lease|control/);
  const pageScript = linuxAutomation.slice(
    linuxAutomation.indexOf('async fn element_for_uid_locked'),
    linuxAutomation.indexOf('async fn active_element_locked'),
  );
  assert.doesNotMatch(pageScript, /session_id|session_token|tab_token|target_id|authorization|lease/);
  assert.match(
    nativeHost,
    /browser_initialization_script\(cdp_tab_token, &location_signal_nonce\)/,
  );
  assert.doesNotMatch(nativeHost, /BINDING_NONCE_PROPERTY/);
  assert.match(nativeHost, /browser_core_page_script_contains_no_task_or_tab_identity/);
});

test('each Linux WebDriver mutation revalidates exact tab and active lease before POST', () => {
  assert.match(
    linuxAutomation,
    /fn registered_control_for_authorization[\s\S]{0,500}binding\.tab_token != authorization\.tab_token[\s\S]{0,600}fn authorize_registered_mutation[\s\S]{0,300}registered_control_for_authorization\(label, authorization\)\?[\s\S]{0,300}refresh_agent_input_window\(authorization\)[\s\S]{0,180}authorize_agent_dispatch\(authorization\)/,
  );
  assert.match(
    linuxAutomation,
    /async fn request_authorized_locked[\s\S]{0,900}current_session_locked\(\)[\s\S]{0,260}authorize_registered_mutation\(label, authorization, emits_takeover_signal\)\?[\s\S]{0,180}raw_request\(session, method, path, body\)/,
  );
  assert.match(linuxAutomation, /browser\/webkit-session-changed-before-dispatch/);
  assert.match(linuxAutomation, /browser\/action-partially-committed/);
  const mutationDispatch = linuxAutomation.slice(
    linuxAutomation.indexOf('pub(super) async fn click_element'),
    linuxAutomation.indexOf('pub(super) async fn shutdown_for_stop'),
  );
  assert.match(
    mutationDispatch,
    /WebDriverCommandPath::segments\(\[\s*"element",\s*element\.as_str\(\),\s*"click",?\s*\]\)/,
  );
  assert.match(
    mutationDispatch,
    /WebDriverCommandPath::segments\(\[\s*"element",\s*element\.as_str\(\),\s*"clear",?\s*\]\)/,
  );
  assert.match(mutationDispatch, /send_keys_to_element_locked/);
  assert.match(mutationDispatch, /"alert\/text"/);
  assert.match(mutationDispatch, /request_authorized_locked/g);
  assert.doesNotMatch(
    mutationDispatch,
    /request_locked\(\s*Method::POST,\s*(?:"actions"|WebDriverCommandPath::segments\(\[\s*"element"|endpoint)/,
  );
});

test('BrowserCore reuses the product blank page and closes the shared driver at last stop', () => {
  assert.match(browserManager, /should_reuse_browser_core_initial_tab/);
  assert.match(browserManager, /fn should_reuse_browser_core_initial_tab[\s\S]{0,300}!background/);
  assert.match(browserManager, /"reusedInitialBlank": true/);
  const stop = browserManager.slice(
    browserManager.indexOf('async fn stop_with_start_lock'),
    browserManager.indexOf('pub async fn stop_for_session'),
  );
  assert.match(stop, /platform::shutdown_browser_core_for_stop\(\)\.await/);
  assert.match(browserManager, /platform::shutdown_browser_core_for_exit\(\)/);
});

test('BrowserCore pageId is stable and page tools fail closed on missing or malformed identity', () => {
  const coreDispatch = browserManager.slice(
    browserManager.indexOf('async fn handle_browser_core_tool'),
    browserManager.indexOf('fn rollback_staged_agent_tab'),
  );
  assert.match(coreDispatch, /let page_id = tab[\s\S]{0,100}\.page_id/);
  assert.match(coreDispatch, /tab_token_for_page_id\(&request\.session_id, page_id\)/);
  assert.match(coreDispatch, /browser\/missing-argument: pageId/);
  assert.match(coreDispatch, /browser\/invalid-argument: pageId/);
  assert.doesNotMatch(coreDispatch, /\.enumerate\(\)[\s\S]{0,120}"id": page_id/);
  assert.doesNotMatch(coreDispatch, /tabs\s*\.get\(index\)/);
});

test('host protocol v3 echoes identity and scopes automation-loss events by session', () => {
  assert.match(browserManager, /if protocol_version != 3/);
  assert.match(browserManager, /"protocol_version": request\.protocol_version/);
  assert.match(browserManager, /"request_id": request\.request_id/);
  assert.match(browserManager, /"idempotency_key": request\.idempotency_key/);
  assert.match(browserManager, /for session_id in session_ids[\s\S]{0,220}"browser:automation-unavailable"[\s\S]{0,120}"sessionId": session_id/);
  assert.match(browserManager, /RefreshAgentInput/);
  assert.match(
    browserManager,
    /HostedBrowserOperation::RefreshAgentInput[\s\S]{0,260}refresh_agent_input\(&lease\)/,
  );
  assert.match(
    nativeHost,
    /pub fn refresh_agent_input[\s\S]{0,500}assert_lease\(lease\)[\s\S]{0,500}refresh_agent_input_window\(lease\)/,
  );
});

test('persistence failures after irreversible operations are visible and retried with backoff', () => {
  assert.match(browserManager, /persistence_io: parking_lot::Mutex<\(\)>/);
  assert.match(browserManager, /persistence_warnings: parking_lot::Mutex<HashMap<String, String>>/);
  assert.match(browserManager, /persistence_retries: parking_lot::Mutex<HashSet<String>>/);
  assert.match(browserManager, /let _persistence_guard = (?:self|manager)\.persistence_io\.lock\(\)/);
  assert.match(browserManager, /"browser:persistence-warning"/);
  assert.match(browserManager, /"browser:persistence-restored"/);
  assert.match(browserManager, /delay = delay\.saturating_mul\(2\)\.min\(Duration::from_secs\(30\)\)/);
  assert.match(browserManager, /status\["persistenceWarning"\] = json!\(warning\)/);
});

test('popup reuses only a fully begun lease and other popups become User-controlled', () => {
  const popupHandler = nativeHost.slice(
    nativeHost.indexOf('.on_new_window'),
    nativeHost.indexOf('let webview = match window.add_child'),
  );
  assert.match(popupHandler, /retain_agent_operation_for_popup\(&popup_session_id, &popup_tab_token\)/);
  assert.match(popupHandler, /create_popup_tab\(&session_id, url\.to_string\(\), authorization\)/);
  assert.doesNotMatch(popupHandler, /agent_input_in_progress/);
  assert.doesNotMatch(popupHandler, /agent_initiated/);
  assert.match(browserManager, /if let Some\(retained\) = authorization/);
  assert.match(browserManager, /create_agent_popup_tab/);
  const agentPopup = browserManager.slice(
    browserManager.indexOf('async fn create_agent_popup_tab'),
    browserManager.indexOf('async fn create_native_bound_tab'),
  );
  assert.match(agentPopup, /create_tab_for_agent\(/);
  assert.match(agentPopup, /ensure_hosted_caller_epoch_live\(/);
  assert.match(agentPopup, /authorize_popup_agent_operation\(retained\)/);
  assert.match(agentPopup, /commit_created_tab_for_agent\(/);
  // User popups defer publication to the page-or-download verdict (from_popup
  // flag); the toolbar path keeps immediate publication.
  assert.match(browserManager, /create_native_bound_tab\(&app, browser_session_id, url, false, true\)/);
  assert.match(browserManager, /create_native_bound_tab\(&app, browser_session_id, url, background, false\)/);
  // Exactly those two call sites: a future caller must pick a side
  // explicitly instead of inheriting an unpinned publication policy.
  assert.equal(
    (browserManager.match(/create_native_bound_tab\(&app, browser_session_id, url,/g) || []).length,
    2,
  );
});

test('restore cancellation and orphan cleanup preserve data for existing sessions', () => {
  assert.match(browserManager, /RestoredExisting => Some\("restored_session"\)/);
  assert.match(browserManager, /record_prepare_generation/);
  assert.match(browserManager, /prepare_generation_revision/);
  assert.match(browserManager, /rollback_prepared_session/);
  assert.match(nativeHost, /rollback_prepare_generation/);
  assert.match(browserManager, /close_session_preserving_restore/);
  assert.match(browserManager, /pub fn reconcile_session_files/);
  assert.match(browserManager, /browser_workspace_restore_dir/);
  assert.match(browserManager, /browser_workspaces_dir/);
  assert.match(browserManager, /browser_session_mcp_dir/);
  assert.match(browserManager, /bind_session_validator/);
  assert.match(browserManager, /mark_session_deleted/);
  assert.match(browserManager, /ensure_browser_session_allowed/);
  assert.match(browserManager, /startup_reconcile_cutoff: SystemTime/);
  assert.match(browserManager, /modified >= startup_cutoff/);
});

test('transient host requests are not replayed across processes and cancellation waits for ACK', () => {
  const spawnWatch = browserManager.slice(
    browserManager.indexOf('pub fn spawn_watch'),
    browserManager.indexOf('// -----------------------------------------------------------------------\n    // Lifecycle'),
  );
  assert.match(spawnWatch, /reset_host_request_directory_for_process_start/);
  assert.match(browserManager, /std::fs::rename\(request_dir, &candidate\)/);
  assert.match(nativeState, /CancelAwaitingCompletion/);
  assert.match(nativeState, /CancelPendingRollback\(Value\)/);
  assert.match(nativeState, /acknowledge_cancellation/);
  assert.match(browserManager, /acknowledge_request_cancellation/);
  assert.match(browserManager, /tokio::time::sleep\(Duration::from_millis\(250\)\)/);

  const scopedStop = browserManager.slice(
    browserManager.indexOf('async fn stop_with_start_lock'),
    browserManager.indexOf('pub async fn stop_for_session'),
  );
  assert.doesNotMatch(scopedStop, /clear_host_request_files/);
});

test('one failing cancellation compensation does not starve other session requests', () => {
  const prepareRequests = browserManager.slice(
    browserManager.indexOf('async fn prepare_requested_native_surfaces'),
    browserManager.indexOf('async fn process_hosted_cancellation'),
  );
  assert.match(prepareRequests, /let mut errors = Vec::new\(\)/);
  assert.match(prepareRequests, /blocked_requests\.insert\(cancellation_path\.with_extension\("json"\)\)/);
  assert.match(prepareRequests, /for request_path in request_paths/);
  assert.match(prepareRequests, /if blocked_requests\.contains\(&request_path\)/);
  assert.match(prepareRequests, /errors\.push\(format!\("\{\}: \{error\}"/);
  assert.match(prepareRequests, /Err\(errors\.join\("; "\)\)/);
  // Collect every artifact error in this pass; `?` must not abort the scan early.
  assert.doesNotMatch(prepareRequests, /\.await\?/);
  assert.doesNotMatch(prepareRequests, /write_hosted_response\([^;]+\)\?/);
});

test('Host Core precisely compensates cancellation persistence before operation and staging ACK', () => {
  const prepareRequests = browserManager.slice(
    browserManager.indexOf('async fn prepare_requested_native_surfaces'),
    browserManager.indexOf('async fn process_hosted_cancellation'),
  );
  assert.match(
    prepareRequests,
    /matches!\(request\.operation, HostedBrowserOperation::CoreTool\)/,
  );
  assert.match(prepareRequests, /tokio::select!\s*\{\s*biased;/);
  assert.match(
    prepareRequests,
    /wait_for_hosted_cancellation\(&cancellation_path\)/,
  );
  assert.match(prepareRequests, /core_cancellation_needs_compensation/);
  assert.match(prepareRequests, /"kind": "cancelled_core_request"/);
  assert.match(
    browserManager,
    /Some\("cancelled_core_request"\)[\s\S]*cancel_in_flight_core_request/,
  );
  assert.match(nativeHost, /pub fn cancel_in_flight_core_request/);
  assert.match(nativeHost, /cancel_agent_operation_for_session\(session_id\)/);
  assert.match(nativeHost, /created_by_request_id\.as_deref\(\) == Some\(request_id\)/);
  assert.match(nativeState, /pub\(super\) fn cancel_agent_operation_for_session/);
  assert.match(
    browserManager,
    /async fn wait_for_hosted_cancellation\(path: &Path\)/,
  );
});

test('native visibility uses host generation and sequence so stale renderer requests are inert', () => {
  assert.match(browserManager, /surface_visibility: parking_lot::Mutex<SurfaceVisibilityClock>/);
  assert.match(browserManager, /pub fn begin_surface_generation/);
  assert.match(browserManager, /visibility\.claim\(visibility_generation, visibility_sequence\)/);
  assert.match(browserCommands, /browser_begin_surface_generation/);
  assert.match(browserCommands, /visibility_generation: u64/);
  assert.match(browserCommands, /visibility_sequence: u64/);
});

test('User create, activate, and close display failures have explicit commit boundaries', () => {
  assert.match(nativeHost, /Failed to roll back user-created tab mapping/);
  assert.match(nativeHost, /workspace\.tabs\.remove_token\(tab_token\)/);
  assert.match(nativeHost, /Failed to roll back user tab activation mapping/);
  assert.match(nativeHost, /workspace\.active_tab = previous_active/);
  assert.match(nativeHost, /Failed to show fallback page after Agent tab close/);
  assert.match(nativeHost, /Failed to show fallback page after user tab close/);
  assert.match(nativeHost, /Failed to roll back new-tab display/);
});

test('one global native surface prevents background Agent activation stealing the foreground', () => {
  assert.match(nativeHost, /set_exclusive_workspace_visibility\(&mut self\.workspaces, session_id\)/);
  assert.match(nativeHost, /workspace\.visible = workspace_session_id == session_id/);
  assert.match(
    nativeHost,
    /self\.active_session\.as_deref\(\) == Some\(session_id\)[\s\S]{0,900}workspace_may_present_native_surface\([\s\S]{0,120}session_owns_visible_surface,[\s\S]{0,120}workspace\.visible/,
  );
  assert.match(nativeHost, /session_owns_visible_surface && workspace_visible/);
});

test('remote pages lack global clipboard-read access', () => {
  assert.doesNotMatch(nativeHost, /enable_clipboard_access/);
});

test('embedded downloads stage privately and ask the user through a deferred OS dialog', () => {
  // The engine callback answers at once: it only routes both events to the
  // coordinator and never opens a dialog or touches a file on its stack.
  // Every build shares one typed router, and on Linux the per-tab handler is
  // not attached at all (see the download-surface pins below), so the
  // never-closed surface owns the only context-level handler.
  assert.match(nativeHost, /builder\.on_download\(handle_download_event\)/);
  assert.match(nativeHost, /app\.state::<super::super::BrowserDownloads>\(\)/);
  const downloadCallback = nativeHost.match(
    /fn handle_download_event\(webview: tauri::Webview<tauri::Wry>, event: DownloadEvent<'_>\) -> bool \{([\s\S]*?)\n\}/,
  );
  assert.ok(downloadCallback, 'host wires on_download to the coordinator');
  assert.doesNotMatch(
    downloadCallback[1],
    /dialog\(|save_file\(|create_dir|remove_dir|fs::/,
  );
  // The owning page is resolved from the webview label at event time and
  // falls back to the shown workspace: on Linux every download arrives
  // through the always-live download surface, so the label there is the
  // surface's own and cannot name the requesting tab. Before the admission
  // verdict, a staged page popup that turned out to be a download is marked
  // (so its verdict watchdog can never publish a visible tab around a
  // streaming transfer); both popup bookkeeping effects are spawned off the
  // delegate — the native surface lock must never be taken inside a wry
  // callback, where a parallel tab creation may be blocked on the UI thread
  // holding it.
  assert.match(
    nativeHost,
    /DownloadEvent::Requested \{ url, destination \} => \{[\s\S]{0,900}?let popup_app = app\.clone\(\);\s*let popup_url = url\.to_string\(\);\s*let popup_page = downloads\.page_for_request\(webview\.label\(\)\);\s*let popup_label = if downloads\.page_for_label\(webview\.label\(\)\)\.is_some\(\) \{\s*Some\(webview\.label\(\)\.to_string\(\)\)\s*\} else \{\s*None\s*\};\s*let popup_session = popup_page\.as_ref\(\)\.map\(\|page\| page\.session_id\.clone\(\)\);\s*\/\/ The watermark is read on the delegate thread lock-free \(an\s*\/\/ atomic load, not the surface lock\): every popup staged before\s*\/\/ this event has a generation at or below it\.\s*let popup_generation = NEXT_STAGED_POPUP_GENERATION\.load\(Ordering::Relaxed\);\s*tauri::async_runtime::spawn\(async move \{\s*popup_app\s*\.state::<super::super::BrowserManager>\(\)\s*\.note_staged_popup_download\(\s*popup_label\.as_deref\(\),\s*popup_session\.as_deref\(\),\s*&popup_url,\s*popup_generation,\s*\);\s*\}\);\s*match popup_page \{\s*Some\(page\) => downloads\.requested\(app, page, &url, destination\),\s*\/\/ No shown workspace[\s\S]{0,340}?None => \{\s*eprintln!\("\[browser\] Download denied: no shown workspace to attribute it to"\);\s*downloads\.note_refusal\(&url\);\s*false\s*\}\s*\}\s*\}/,
  );
  assert.doesNotMatch(downloadCallback[1], /download_session_id|download_tab_token/);
  // The engine callback must not take the surface lock inline; the only
  // BrowserManager access is inside the spawned effects above.
  assert.doesNotMatch(downloadCallback[1], /native_surface/);
  assert.match(nativeHost, /app\.state::<super::super::BrowserDownloads>\(\)\.register_page\(\s*&label,\s*super::super::DownloadPage \{\s*session_id: session_id\.to_string\(\),\s*tab: tab_token\.to_string\(\),\s*\},\s*\);/);
  assert.match(
    nativeHost,
    /DownloadEvent::Finished \{ url, path, success \} => \{\s*let popup_page = downloads\.page_for_request\(webview\.label\(\)\);\s*\/\/[\s\S]{0,700}?downloads\.finished\(\s*app,\s*&url,\s*path\.as_deref\(\),\s*success,\s*popup_page\.as_ref\(\),?\s*\);\s*\/\/ The transfer settled[\s\S]{0,1800}?let popup_label = if downloads\.page_for_label\(webview\.label\(\)\)\.is_some\(\) \{\s*Some\(webview\.label\(\)\.to_string\(\)\)\s*\} else \{\s*None\s*\};\s*let popup_session = popup_page\.as_ref\(\)\.map\(\|page\| page\.session_id\.clone\(\)\);\s*let popup_release_siblings = downloads\.in_flight_for_url\(&url\) == 0;\s*tauri::async_runtime::spawn\(async move \{\s*popup_app\s*\.state::<super::super::BrowserManager>\(\)\s*\.settle_staged_popup_download\(\s*popup_label\.as_deref\(\),\s*popup_session\.as_deref\(\),\s*&popup_url,\s*popup_release_siblings,\s*\);\s*\}\);\s*false\s*\}/,
  );
  // Sibling claims are released only once none of the URL's transfers still
  // stream: two genuine same-URL downloads on Linux are marked wholesale,
  // and releasing the survivor's claim mid-transfer would let its watchdog
  // publish a visible tab around a streaming transfer.
  assert.match(
    nativeHost,
    /let popup_release_siblings = downloads\.in_flight_for_url\(&url\) == 0;/,
  );
  assert.match(browserDownloads, /pub\(crate\) fn in_flight_for_url\(&self, url: &Url\) -> usize/);

  // Linux: one never-closed download surface owns the single context-level
  // handler. wry registers one per build with no dedupe, tauri resolves each
  // handler's webview from its build-time label, and tauri-runtime-wry keeps
  // the shared context alive for the process — so the first-built tab's
  // handler answered everything and, once closed, cancelled every download
  // before any app code ran. The surface removes both failure modes.
  assert.match(nativeHost, /const DOWNLOAD_SURFACE_LABEL: &str = "agent-browser-download-surface";/);
  assert.match(
    nativeHost,
    /let attach_per_tab_download_handler =\s*attach_per_tab_download_handler\(app, &window, platform, data_directory\);/,
  );
  assert.match(
    nativeHost,
    /let builder = if attach_per_tab_download_handler \{\s*builder\.on_download\(handle_download_event\)\s*\} else \{\s*builder\s*\};/,
  );
  assert.match(
    nativeHost,
    /fn ensure_download_surface<P: PlatformWebviewConfig>\(\s*app: &tauri::AppHandle,\s*window: &tauri::Window,\s*platform: &P,\s*data_directory: &Path,\s*\) -> bool \{/,
  );
  assert.match(
    nativeHost,
    /#\[cfg\(target_os = "linux"\)\]\s*fn ensure_download_surface/,
  );
  assert.match(
    nativeHost,
    /if app\.get_webview\(DOWNLOAD_SURFACE_LABEL\)\.is_some\(\) \{\s*return true;\s*\}/,
  );
  // The download surface never registers a page: its requests resolve
  // through the shown workspace.
  assert.doesNotMatch(
    nativeHost,
    /register_page\(\s*DOWNLOAD_SURFACE_LABEL/,
  );
  // Closed tabs drop their attribution pages with their core binding, and a
  // closed session drops all of them at once.
  assert.match(nativeHost, /fn unregister_tab_surface\(downloads: Option<&super::super::BrowserDownloads>, label: &str\) \{\s*super::unregister_browser_core_webview_binding\(label\);\s*if let Some\(downloads\) = downloads \{\s*downloads\.unregister_page\(label\);\s*\}\s*\}/);
  assert.match(nativeHost, /\.unregister_page\(label\);/);
  assert.match(nativeHost, /\.forget_all_pages\(\);/);
  assert.match(nativeHost, /\.forget_session_pages\(session_id\);/);
  // On macOS and Windows the download delegate dies with the webview, so a
  // closed tab's in-flight downloads can never report: forget settles them
  // (freeing the live slot) and releases their seat in the URL's completion
  // batch. Linux rides the never-closed surface and keeps reporting.
  assert.match(
    nativeHost,
    /#\[cfg\(not\(target_os = "linux"\)\)\]\s*if let Some\(downloads\) = downloads \{\s*if let Some\(page\) = downloads\.page_for_label\(label\) \{\s*downloads\.reports_lost\(app, &page\);\s*\}\s*\}/,
  );
  // The shown workspace is mirrored into the coordinator at every visibility
  // transition — including closing the shown session while others remain and
  // quarantining a failed restore, where a stale mirror would admit
  // downloads into a dead session and every notice would be dropped.
  assert.match(nativeHost, /fn sync_shown_download_page\(&self, app_handle: &tauri::AppHandle\) \{/);
  assert.match(nativeHost, /\.set_shown_page\(page\);/);
  assert.match(
    nativeHost,
    /self\.active_session = None;\s*\/\/ The mirror must stop naming the closed session[\s\S]{0,220}?self\.sync_shown_download_page\(app\);/,
  );
  assert.match(
    nativeHost,
    /let quarantine_result = self\.quarantine_workspace_for_failed_restore\(session_id\);\s*\/\/ Quarantine revokes[\s\S]{0,400}?self\.sync_shown_download_page\(app\);\s*quarantine_result\?;/,
  );
  // Compensation that removes a tab can change the active tab; the mirror
  // follows there too.
  assert.match(
    nativeHost,
    /emit_control_changed\(app, session_id, &workspace\.active_tab, control\.snapshot\(\)\);\s*\/\/ The compensation can change the active tab[\s\S]{0,120}?self\.sync_shown_download_page\(app\);/,
  );
  // A tab webview that is closed without reaching the workspace (insert
  // failure, staged-create rollback) still forgets its attribution page.
  assert.match(
    nativeHost,
    /if let Err\(error\) = workspace\.tabs\.insert\(entry\) \{\s*if let Some\(webview\) = app\.get_webview\(&created_label\) \{\s*let _ = webview\.close\(\);\s*\}\s*forget_tab_surface\(Some\(app\), &created_label\);/,
  );
  assert.match(
    nativeHost,
    /if let Some\(label\) = staged_label \{\s*if let Some\(webview\) = app\.get_webview\(label\) \{\s*let _ = webview\.close\(\);\s*\}\s*forget_tab_surface\(Some\(app\), label\);/,
  );

  // Without a staging file the download is still denied, and the notice
  // exposes the origin of a URL that may carry one-time tokens.
  assert.match(browserDownloads, /const EVENT_BLOCKED: &str = "browser:download-blocked";/);
  // The refusal notice exposes the origin of a URL that may carry one-time
  // tokens and says why: unavailable staging (`staging`) or the live cap
  // (`limit`), so one page cannot grow staging without bound.
  assert.match(browserDownloads, /const MAX_LIVE_DOWNLOADS: usize = 16;/);
  assert.match(browserDownloads, /fn has_capacity\(&self\) -> bool \{\s*self\.downloads\.len\(\) < MAX_LIVE_DOWNLOADS\s*\}/);
  // The cap is enforced where downloads are admitted, so every caller is
  // refused at exactly MAX live records.
  assert.match(
    browserDownloads,
    /fn begin\(&mut self, download: Download\) -> Result<Vec<Effect>, CapacityFull> \{\s*if !self\.has_capacity\(\) \{\s*return Err\(CapacityFull\);\s*\}/,
  );
  // Pathless completions are attributed through one per-URL batch that counts
  // its members down; a member resolved through its written path votes too,
  // so no stale batch survives a mixed generation.
  assert.match(
    browserDownloads,
    /struct UrlBatch \{[\s\S]*?remaining: usize,[\s\S]*?outcomes: Vec<bool>,[\s\S]*?anonymous_votes: usize,\s*\}/,
  );
  assert.match(browserDownloads, /fn vote_pathless_finish\(\s*&mut self,\s*url: &str,\s*success: bool,\s*settled_page: Option<&DownloadPage>,\s*\) -> Vec<Effect> \{/);
  assert.match(browserDownloads, /fn resolve_finished_batch\(&mut self, url: &str\) -> Vec<Effect> \{/);
  assert.match(
    browserDownloads,
    /fn emit_blocked\(app: &AppHandle, page: &DownloadPage, url: &Url, reason: &str\) \{[\s\S]{0,420}EVENT_BLOCKED,\s*json!\(\{\s*"sessionId": page\.session_id,\s*"tab": page\.tab,\s*\/\/[^\n]*\n\s*"source": download_source\(url\),\s*"reason": reason,\s*\}\),/,
  );
  assert.match(browserDownloads, /if !self\.registry\.lock\(\)\.has_capacity\(\) \{\s*eprintln!\("\[browser\] Download denied: too many live downloads"\);\s*emit_blocked\(app, &page, url, "limit"\);\s*self\.note_refusal\(url\);\s*return false;/);
  assert.match(browserDownloads, /emit_blocked\(app, &page, url, "staging"\);\s*self\.note_refusal\(url\);\s*return false;/);
  assert.match(browserDownloads, /\(scheme, Some\(host\)\) => format!\("\{scheme\}:\/\/\{host\}\{port\}"\)/);

  // The engine streams into a fresh private directory under the staging root.
  assert.match(
    browserDownloads,
    /let id = new_download_id\(\);\s*let staging_dir = self\.staging_root\.join\(&id\);/,
  );
  assert.match(browserDownloads, /let file_name = sanitize_file_name\(destination\.file_name\(\)\);/);
  assert.match(browserDownloads, /\*destination = staged_file\.clone\(\);/);

  // A blocking dialog must not run on the UI thread, so the prompt is
  // deferred and non-blocking.
  assert.match(
    browserDownloads,
    /tauri::async_runtime::spawn\(async move \{\s*app\.state::<BrowserDownloads>\(\)\s*\.prompt\(&app, &notice\.id, &notice\.file_name\);/,
  );
  assert.match(browserDownloads, /\.save_file\(move \|picked\|/);
  assert.doesNotMatch(browserDownloads, /blocking_save_file|blocking_show/);

  // Placement and cleanup never block the UI thread, and the staging-root
  // containment check — whose filesystem-resolved comparison stats the
  // destination's parent — runs on the blocking thread next to the placement.
  assert.match(
    browserDownloads,
    /let staging_root = self\.staging_root\.clone\(\);\s*let app = app\.clone\(\);\s*tauri::async_runtime::spawn_blocking\(move \|\| \{\s*let rejected =\s*destination_inside_staging\(&destination, &staging_root\);\s*let placed =\s*!rejected && place_staged_file\(&staged_file, &destination, &id\)\.is_ok\(\);/,
  );
  // The containment guard resolves the destination's parent through the
  // filesystem (the resolver is injected so tests can stand in for a
  // symlinked or case-insensitive folder): a destination that reaches the
  // root through such a spelling must fail the placement too, or a saved
  // file would land inside the root and be swept away at the next startup.
  assert.match(
    browserDownloads,
    /fn destination_inside_staging_with<R>\(destination: &Path, staging_root: &Path, resolve: R\) -> bool\s*where\s*R: Fn\(&Path\) -> io::Result<PathBuf>,\s*\{\s*if destination\.starts_with\(staging_root\) \{\s*return true;\s*\}\s*let resolved_destination = destination\.parent\(\)\.and_then\(\|parent\| resolve\(parent\)\.ok\(\)\);\s*let resolved_root = resolve\(staging_root\)\.ok\(\);/,
  );
  // A cross-volume copy streams through a sibling named after the download,
  // so a process killed mid-copy leaves one attributable `.part` behind, and
  // the copied-error guard keeps a truncated transfer out of the destination.
  assert.match(browserDownloads, /&format!\("\.pinvou-\{id\}\.part"\)/);
  // The staged bytes are flushed before the destination name can appear —
  // for the same-volume rename and for the copy's swap alike.
  assert.match(browserDownloads, /sync\(staged_file\)\?;\s*match rename\(staged_file, destination\)/);
  assert.match(
    browserDownloads,
    /let copied = copy\(&mut source, &mut target\)\.and_then\(\|_\| target\.sync_all\(\)\);\s*\/\/ Windows refuses to rename a file that is still open\.\s*drop\(target\);\s*copied\?;/,
  );
  assert.match(
    browserDownloads,
    /spawn_blocking\(move \|\| discard_directory\(&staging_dir\)\);/,
  );

  // An earlier process's own staging leftovers cannot survive a restart,
  // entries the coordinator does not own are never swept, and the coordinator
  // is created before any browser WebView exists.
  assert.match(
    browserDownloads,
    /pub\(crate\) fn new\(staging_root: PathBuf\) -> Self \{\s*discard_staging_leftovers\(&staging_root\);/,
  );
  assert.match(
    browserDownloads,
    /fn is_staging_entry_id\(name: &OsStr\) -> bool \{[\s\S]{0,320}?name\.len\(\) == 32[\s\S]{0,320}?matches!\(byte, b'0'\.\.=b'9' \| b'a'\.\.=b'f'\)/,
  );
  assert.match(
    browserDownloads,
    /fn discard_staging_leftovers\(root: &Path\) \{\s*let Ok\(entries\) = std::fs::read_dir\(root\) else \{\s*return;\s*\};/,
  );
  assert.match(
    browserPaths,
    /pub fn browser_download_staging_dir\(\) -> PathBuf \{\s*browser_home\(\)\.join\("downloads"\)/,
  );
  assert.match(
    tauriApp,
    /app\.manage\(features::browser::BrowserDownloads::new\(\s*crate::platform::paths::browser_download_staging_dir\(\),\s*\)\);/,
  );
  assert.match(
    tauriApp,
    /commands::browser::browser_download_save_as,\s*commands::browser::browser_download_discard,\s*commands::browser::browser_download_pending,\s*commands::startup::report_frontend_startup,/,
  );
  assert.match(
    browserCommands,
    /#\[tauri::command\(async\)\]\s*pub fn browser_download_save_as\(/,
  );
  // A stranded `unsaved` download can be given up on; its staged file is
  // deleted and the notice reads as cancelled.
  assert.match(
    browserCommands,
    /#\[tauri::command\(async\)\]\s*pub fn browser_download_discard\(\s*app: tauri::AppHandle,\s*download_id: String,\s*downloads: State<'_, BrowserDownloads>,\s*\) -> Result<\(\), String> \{\s*downloads\.discard\(&app, &download_id\);\s*Ok\(\(\)\)\s*\}/,
  );
  // A notice whose event landed while the workspace was not mounted is
  // re-reported on mount from the backend's live `unsaved` records.
  assert.match(
    browserCommands,
    /#\[tauri::command\(async\)\]\s*pub fn browser_download_pending\(downloads: State<'_, BrowserDownloads>\) -> Vec<Value> \{\s*downloads\.pending_unsaved\(\)\s*\}/,
  );
  // A deferred prompt whose record left the asking state before the spawned
  // task runs (a lost-tab settle, a failed transfer) releases the serialized
  // dialog slot instead of opening a dialog nothing will ever answer.
  assert.match(
    browserDownloads,
    /fn prompt\(&self, app: &AppHandle, id: &str, file_name: &str\) \{\s*\{\s*let mut registry = self\.registry\.lock\(\);\s*if !registry\.is_asking\(id\) \{\s*let effects = registry\.abandon_prompt\(id\);\s*drop\(registry\);\s*self\.perform\(app, effects\);\s*return;\s*\}\s*\}/,
  );
  // Refusal credits are bounded, so a storm of refused distinct URLs cannot
  // grow them without limit.
  assert.match(browserDownloads, /const MAX_REFUSAL_CREDITS: usize = 1024;/);
  // A staged download waits in an owner-only directory: another local user
  // on a shared host cannot read an in-flight transfer, and a directory that
  // cannot be restricted refuses the download.
  assert.match(
    browserDownloads,
    /if let Err\(error\) = crate::platform::os::try_make_private_dir\(&staging_dir\) \{[\s\S]{0,240}?emit_blocked\(app, &page, url, "staging"\);\s*self\.note_refusal\(url\);\s*return false;/,
  );
  // A staging root that cannot be made absolute (no working directory) puts
  // downloads out of service instead of sending the engine to a
  // cwd-relative path.
  assert.match(
    browserDownloads,
    /let staging_root = absolute_staging_root_with\(\s*staging_root\.as_path\(\),\s*std::env::current_dir\(\)\.ok\(\)\.as_deref\(\),\s*\);\s*let usable = staging_root\.is_some\(\);[\s\S]{0,400}?unavailable: std::sync::atomic::AtomicBool::new\(!usable\),/,
  );
  // Per-tab engines lose completions when the owning webview dies; the
  // coordinator settles such records and releases their batch seats.
  assert.match(browserDownloads, /fn report_lost\(&mut self, id: &str, url: &str\) -> Vec<Effect> \{/);
  assert.match(browserDownloads, /pub\(crate\) fn reports_lost\(&self, app: Option<&tauri::AppHandle>, page: &DownloadPage\) \{/);
  assert.match(browserDownloads, /let lost = registry\.loss_ids_of_page\(page\);/);
  assert.match(browserDownloads, /settlement_pending: bool,/);
  assert.match(browserDownloads, /fn mark_settlement_pending\(&mut self, url: &str, settled_page: Option<&DownloadPage>\)/);
});

test('download events and notices carry names and outcomes but no URL or local path', () => {
  assert.match(
    browserDownloads,
    /"downloadId": self\.id,\s*"fileName": self\.file_name,/,
  );
  assert.match(browserDownloads, /fields\.insert\("outcome"\.into\(\), json!\(outcome\.as_str\(\)\)\);/);
  assert.doesNotMatch(browserDownloads, /"(destination|path|url)": /);
  // The retry only re-opens the dialog for a transfer that is still staged,
  // and a repeated request never queues a second dialog.
  const askAgain = browserDownloads.match(/fn ask_again\([^]*?\n {4}\}/);
  assert.ok(askAgain, 'the coordinator implements the retry');
  assert.match(
    askAgain[0],
    /download\.transfer != Transfer::Succeeded \|\| download\.intent != Intent::Unsaved \{\s*return Err\(DOWNLOAD_NOT_RETRYABLE\);/,
  );
  assert.match(
    askAgain[0],
    /matches!\(download\.intent, Intent::Asking \{ again: true \}\) \{\s*return Ok\(Vec::new\(\)\);/,
  );
  assert.match(
    askAgain[0],
    /download\.intent = Intent::Asking \{ again: true \};\s*self\.waiting\.push_back\(id\.to_string\(\)\);/,
  );

  assert.match(browserView, /listenTauri\('browser:download-blocked'/);
  assert.match(
    browserView,
    /payload\.reason === 'limit'\s*\? t\.browserDownloadBusy\(payload\.source \|\| ''\)\s*: payload\.reason === 'unavailable'\s*\? t\.browserDownloadUnavailable\(payload\.source \|\| ''\)\s*: payload\.reason === 'staging'\s*\? t\.browserDownloadBlocked\(payload\.source \|\| ''\)\s*: t\.browserDownloadBlockedGeneric\(payload\.source \|\| ''\)/,
  );
  assert.match(browserView, /listenTauri\('browser:download-started', \(event\) => \{[\s\S]{0,160}if \(payload\.sessionId !== sessionId\) return;[\s\S]{0,160}dispatchDownloadNotice\(\{ type: 'report', notice: downloadStartedNotice\(t, payload\) \}\);/);
  assert.match(browserView, /listenTauri\('browser:download-finished', \(event\) => \{[\s\S]{0,160}if \(payload\.sessionId !== sessionId\) return;[\s\S]{0,160}dispatchDownloadNotice\(\{ type: 'report', notice \}\);/);
  assert.match(
    browserView,
    /invokeTauri\('browser_download_save_as', \{ downloadId: downloadNotice\.downloadId \}\)/,
  );
  assert.match(browserView, /downloadNoticeCanSaveAs\(downloadNotice\) && \(/);
  assert.match(browserView, /data-testid="browser-download-notice"[\s\S]{0,60}role="status"/);
  // A stopped browser drops its notices with the rest of its UI state.
  assert.match(
    browserView,
    /dispatchPersistenceWarning\(\{ type: 'clear' \}\);\s*dispatchDownloadNotice\(\{ type: 'reset' \}\);/,
  );
});

test('download round-3 fixes are pinned: writable-handle sync, refusal accounting, unavailable degradation, placement guard', () => {
  // The placement flush opens the staged file for writing: Windows refuses
  // FlushFileBuffers on a read-only handle, so a plain File::open would fail
  // every placement there.
  assert.match(browserDownloads, /fn sync_staged_bytes\(staged: &Path\) -> io::Result<\(\)> \{\s*std::fs::OpenOptions::new\(\)\s*\.read\(true\)\s*\.write\(true\)\s*\.open\(staged\)/);
  assert.doesNotMatch(browserDownloads, /File::open\(staged\)\.and_then/);

  // A refused download's engine-side cancellation report is spent on a
  // per-URL credit instead of voting in the batch; every refusal path notes
  // the credit, and the no-shown-workspace refusal in the host does too.
  assert.match(browserDownloads, /refusal_credits: HashMap<String, usize>,/);
  assert.match(browserDownloads, /fn note_refusal\(&mut self, url: &str\) \{/);
  assert.match(
    browserDownloads,
    /pub\(crate\) fn requested\([\s\S]{0,1300}?emit_blocked\(app, &page, url, "limit"\);\s*self\.note_refusal\(url\);\s*return false;/,
  );
  assert.match(browserDownloads, /emit_blocked\(app, &page, url, "staging"\);\s*self\.note_refusal\(url\);/);
  assert.match(browserDownloads, /registry\.note_refusal\(url\.as_str\(\)\);/);
  assert.match(
    browserDownloads,
    /if !success \{[\s\S]{0,200}?refusal_credits[\s\S]{0,600}?return Vec::new\(\);\s*\}\s*\}/,
  );
  assert.match(nativeHost, /None => \{[\s\S]{0,220}?downloads\.note_refusal\(&url\);\s*false\s*\}/);

  // A Linux download surface that cannot be created puts downloads out of
  // service (fail closed) instead of attaching per-tab handlers that would
  // mis-attribute and later cancel everything silently.
  assert.match(
    nativeHost,
    /fn ensure_download_surface[\s\S]{0,900}?mark_unavailable\(\);[\s\S]{0,900}?mark_unavailable\(\);[\s\S]{0,900}?mark_unavailable\(\);[\s\S]{0,900}?mark_unavailable\(\);[\s\S]{0,600}?true\s*\}/,
  );
  assert.match(
    browserDownloads,
    /unavailable\s*\.load\(std::sync::atomic::Ordering::Relaxed\)\s*\{\s*eprintln!\("\[browser\] Download denied: downloads are unavailable"\);\s*let page = self\.shown_page\.lock\(\)\.clone\(\)\.unwrap_or\(page\);\s*emit_blocked\(app, &page, url, "unavailable"\);\s*self\.note_refusal\(url\);/,
  );
  assert.match(nativeHost, /WebviewBuilder::new\(DOWNLOAD_SURFACE_LABEL, WebviewUrl::External\(url\)\)\.focused\(false\);/);

  // The device check repeats on the final stem: a cut can strip padding
  // around a reserved name, and Windows ignores trailing spaces before the
  // dot when it reads the device segment.
  assert.match(
    browserDownloads,
    /!stem\.starts_with\('_'\) && starts_with_reserved_device_name\(stem\)/,
  );
  assert.match(browserDownloads, /is_reserved_device_name\(segment\.trim_end\(\)\)/);

  // A destination under the staging root — lexically or resolved through
  // the filesystem — fails the placement instead of being renamed into a
  // directory the cleanup then deletes.
  assert.match(browserDownloads, /fn destination_inside_staging\(destination: &Path, staging_root: &Path\) -> bool \{/);
  assert.match(
    browserDownloads,
    /let rejected =\s*destination_inside_staging\(&destination, &staging_root\);/,
  );

  // The shown workspace mirror is refreshed when a tab switch commits, not
  // only at session visibility transitions.
  assert.match(
    nativeHost,
    /emit_control_changed\(app, session_id, tab_token, control\.snapshot\(\)\);\s*self\.sync_shown_download_page\(app\);/,
  );
  assert.match(
    nativeHost,
    /emit_control_changed\(app, session_id, &workspace\.active_tab, snapshot\);\s*self\.sync_shown_download_page\(app\);/,
  );
  // Every tab close routes the attribution page away with the binding.
  assert.doesNotMatch(nativeHost, /super::unregister_browser_core_webview_binding\(&entry\.label\)/);
});
