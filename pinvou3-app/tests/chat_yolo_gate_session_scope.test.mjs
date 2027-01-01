#!/usr/bin/env node
// Regression pins for the YOLO gating path of regular-chat bound sessions:
// session identity must be re-checked after every await against
// activeSessionIdRef.current (latest rendered value) — the closure's
// activeSessionId is a render-time constant whose self-comparison is always
// true. Clicking YOLO on unbound A and switching to bound-but-unconfirmed B
// while the query is in flight would let B be flipped by exitPlanToYolo with
// no card.
// Precedents: chat_cancel_session_scope.test.mjs (post-await writes scoped per
// session source pattern) and right_dock_occlusion_gate.test.mjs (the
// activeSessionIdRef comparison pattern).
// （resolveBindingForGate / handleModeChipSwitch / confirmChatYoloSwitch）
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
// 真实模块注入（round-34 M4 liveness harness）：needsYoloConfirmation 与
// 未知绑定哨兵用生产体，不用桩复制。
import { needsYoloConfirmation } from '../src/features/codex/code-permission-state.js';
import { CHAT_YOLO_GATE_UNKNOWN_BINDING } from '../src/features/chat/chat-workspace-binding.js';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const chatPath = path.join(here, '..', 'src', 'features', 'chat', 'ChatView.jsx');
// Normalize CRLF so the multi-line anchors below behave the same on a Windows
// working tree (core.autocrlf=true) as in CI.
const src = fs.readFileSync(chatPath, 'utf8').replace(/\r\n/g, '\n');

// 1. resolveBindingForGate's post-await state write must be compared against the
//    latest ref value (comparison against the render-time constant is always
//    true, a dead guard). #464 round-6 finding 8a introduced a generation-guarded
//    cache write in the same block, so the state write is allowed to carry the
//    binding-sid bookkeeping; what stays pinned is the ref comparison itself.
assert.match(
  src,
  /if \(sid === activeSessionIdRef\.current\) \{\n\s*(?:bindingSidRef\.current = sid;\n\s*)?setSessionWorkspaceBinding\(normalized\);/,
  'binding state write after await must compare against activeSessionIdRef.current',
);
assert.doesNotMatch(
  src,
  /if \(sid === activeSessionId\) setSessionWorkspaceBinding/,
  'render-const comparison is a dead guard (always true in the closure)',
);

// 2. handleModeChipSwitch re-checks the latest ref value after the binding query await —
//    AND the lifecycle generation: the session-switch effect bumps it on EVERY
//    session change, so an A→B→A round trip re-matches the sid while the click's
//    lifecycle is already discarded (zhuowp round-4 P2 — native parity: the native
//    lane captures the entry generation before its await).
assert.match(
  src,
  /const genAtGate = pendingChatYoloDialogGenRef\.current;\s*await resolveBindingForGate\(gateSid\);[\s\S]{0,600}?if \(gateSid !== activeSessionIdRef\.current \|\| pendingChatYoloDialogGenRef\.current !== genAtGate\) return false;/,
  'gate must capture the lifecycle generation before the first await and re-check it together with the active session (round-7 P2: the query result no longer feeds the adjudication, but the await and its staleness re-check stay)',
);

// 3. Re-check again after the prefs query await (the second await), with the
//    same generation condition.
const rechecks = src.match(/if \(gateSid !== activeSessionIdRef\.current \|\| pendingChatYoloDialogGenRef\.current !== genAtGate\) return false;/g) || [];
assert.ok(
  rechecks.length >= 2,
  `both awaits (binding query + prefs read) must be followed by the ref+generation re-check, found ${rechecks.length}`,
);

// 4. The confirm card owns its dialog identity: the post-await generation
//    check supersedes the old live-active sid re-read (a switch-away always
//    bumps the generation via the session-switch effect, so a superseded
//    confirm discards instead of consuming whichever refs are current —
//    round-8 R8-1).
assert.match(
  src,
  /await bridge\.interaction\.confirmCodeYolo\(\);[\s\S]{0,240}if \(pendingChatYoloDialogGenRef\.current !== genAtConfirm\) \{/,
  'confirm must re-verify its dialog generation after the save round-trip before any dispatch (round-8 R8-1; supersedes the old live-active sid re-read)',
);
assert.match(
  src,
  /pendingChatYoloSwitchSidRef\.current = gateSid;[\s\S]{0,200}?setPendingChatYoloSwitch\(true\);/,
  'opening the confirm card must capture the gate sid',
);

// 5. Switching sessions invalidates the old session's confirm card and error message.
assert.match(
  src,
  /setPendingChatYoloSwitch\(false\);\s*\n\s*setChatYoloConfirmError\(''\);\s*\n\s*\}, \[activeSessionId\]\);/,
  'session switch must reset the pending confirm card and its error',
);

// 6. The gating path must not retain render-time constant self-comparison (dead guard shape).
assert.doesNotMatch(
  src,
  /if \(gateSid !== activeSessionId\)/,
  'self-referential closure comparison must not come back',
);

// 7. Decision glue: the confirm card must open driven by the
//    needsYoloConfirmation(prefs) verdict, capturing the verdict sid when it
//    opens.
assert.match(
  src,
  /if \(needsYoloConfirmation\(prefs\)\) \{\s*\n[^\n]*\n[^\n]*\n\s*pendingChatYoloDialogGenRef\.current \+= 1;\s*\n\s*pendingChatYoloSwitchSidRef\.current = gateSid;/,
  'the confirm card must be driven by needsYoloConfirmation(prefs), bump the dialog generation, and capture the gate sid (round-8 R8-1)',
);

// 8. Decision glue: the catch on binding query failure must fail closed and
//    return the unknown-binding sentinel (treat as bound, ask once too often),
//    never silently pass as unbound.
assert.match(
  src,
  /\} catch \{\s*\n(?:[^\n]*\n){1,6}?\s*return CHAT_YOLO_GATE_UNKNOWN_BINDING;/,
  'the binding-query catch must fail closed by returning CHAT_YOLO_GATE_UNKNOWN_BINDING',
);

// 9. The final action must target the verdict sid: activeSessionIdRef is a
//    render-time mirror that can lag the bridge store by a frame, which the
//    ref check cannot cover; the bridge's argument-less exitPlanToYolo reads
//    the live active at call time and would swap the target for the
//    post-switch session. The verdict sid must reach the command as a
//    parameter (bridge-side behavior pinned by
//    interaction_write_routing.test.mjs).
assert.match(
  src,
  /await bridge\.interaction\.exitPlanToYolo\(gateSid\);/,
  'handleModeChipSwitch must pass the adjudicated sid to exitPlanToYolo',
);
assert.match(
  src,
  /await bridge\.interaction\.exitPlanToYolo\(sidAtConfirm\);/,
  'confirmChatYoloSwitch must pass the captured sid to exitPlanToYolo (captured before the await, round-8 R8-1)',
);
assert.doesNotMatch(
  src,
  /await bridge\.interaction\.exitPlanToYolo\(pendingChatYoloSwitchSidRef\.current\);/,
  'confirmChatYoloSwitch must not re-read the shared sid ref after the await (round-8 R8-1)',
);
assert.doesNotMatch(
  src,
  /bridge\.interaction\.exitPlanToYolo\(\s*\)/,
  'the gate paths must not fall back to the live-active exitPlanToYolo() form (any call shape)',
);

// 10. 评审 P2：Auto→Yolo 逃生在 Web 必须可达，而进入 Auto 必须仍被挡住。
//     Web 桥带 setSessionMode 后，存在性守卫不再区分表面：进入 Auto 若只
//     靠守卫，浏览器用户会把会话切进一个自己无法发送（webAutoSendBlocked）
//     也无法决策审批卡（decideApproval 不在 Web 白名单）的档位。
//     Auto→Yolo 走同一命令、在 Web 可达；进入 Auto 显式挡 Web。
const autoEntry = src.slice(
  src.indexOf('if (target === \'auto\') {'),
  src.indexOf("if (target !== 'yolo') return;"),
);
assert.match(
  autoEntry,
  /if \(isWeb \|\| typeof bridge\.interaction\.setSessionMode !== 'function'\) return;/,
  'entering Auto must stay blocked on the web surface (approval cards have no web decision face)',
);
assert.match(
  src,
  /await bridge\.interaction\.setSessionMode\(gateSid, 'yolo'\)/,
  'Auto→Yolo must route through the unified set_session_mode with the adjudicated sid',
);


console.log('chat_yolo_gate_session_scope: ok');

// ── R9 MAJOR 1: the plan-stuck card's Go must pass the same one-time gate ─────────
// The bridge's planStuckGo used to finish with an argument-less exitPlanToYolo():
// a bound regular session went from the plan_stuck card straight to Yolo,
// bypassing the confirm card entirely, and reading the live active at call time
// targeted the post-switch session. The ChatView source scan cannot cover the
// bridge layer, so both bridges' sources are scanned here as well.

const tauriInteractionPath = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge', 'interaction.js');
const webBridgePath = path.join(here, '..', 'src', 'platform', 'web', 'bridge.js');
const tauriInteraction = fs.readFileSync(tauriInteractionPath, 'utf8');
const webBridge = fs.readFileSync(webBridgePath, 'utf8');
const tauriSessionsPath = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge', 'sessions.js');
const tauriSessions = fs.readFileSync(tauriSessionsPath, 'utf8');

// ── round-r8 review P2: the mode switch must surface a failed persist ──────
// The switch commands return { state, persist_error }: `state` is the
// authoritative post-switch mode (the switch IS effective), `persist_error`
// means the sidecar write failed — the surface must show "unsaved: a reopen
// keeps whatever part was saved" instead of silently reporting a saved switch.
// Pinned on both lanes: the unwrap + the modePersistFailed note (dropping
// either turns the red), and the Rust side pins the command shape.
// File-wide regexes pass while individual callers stay unadapted (the
// follow-up P2's own finding), so the coverage is CALL-SITE COUNTED: every
// invoke of the three switch commands in a lane file must be matched by an
// unwrap expression, and the direct pass-through shape must not exist.
// The direct pass-through shape: the invoke result bound and immediately
// handed to applyAuthoritativeModeState with no unwrap in between (the
// envelope would display Auto and reset the ask display). Count parity is
// not assertable (shared-ternary invokes legitimately share one unwrap),
// so the invariant is the negative shape plus the executed check below.
const DIRECT_PASS_RE = /(?:const|let)\s+\w+\s*=\s*await\s+invoke\("(?:set_session_mode|set_plan_mode_next|exit_plan_to_yolo)"[^;]*;\s*applyAuthoritativeModeState\(/;
for (const [label, bridgeSrc] of [['tauri interaction.js', tauriInteraction], ['web bridge.js', webBridge], ['tauri sessions.js', tauriSessions]]) {
  assert.doesNotMatch(
    bridgeSrc,
    DIRECT_PASS_RE,
    label + ': a switch response must not feed applyAuthoritativeModeState directly (the envelope would display Auto and reset the ask display)',
  );
  assert.match(
    bridgeSrc,
    /bt\("modePersistFailed"\)/,
    label + ': a persist failure must surface the unsaved note (round-r8 P2)',
  );
}

// The feature-level lane joins the contract (the follow-up P2: the
// code-lane consumers discarded the durability response entirely — the
// negative shape scans the SINGLE-quoted invokes this file's bridge scan
// misses). performNativeModeSwitch and persistNativeDraftControls must
// both consult persist_error on their ternary outcomes.
const codexViewPath = path.join(here, '..', 'src', 'features', 'codex', 'CodexAcpView.jsx');
const codexView = fs.readFileSync(codexViewPath, 'utf8');
const CODEX_DIRECT_PASS_RE = /(?:const|let)\s+\w+\s*=\s*await\s+invoke\('(?:set_session_mode|set_plan_mode_next|exit_plan_to_yolo)'[^;]*;\s*applyAuthoritativeModeState\(/;
assert.doesNotMatch(
  codexView,
  CODEX_DIRECT_PASS_RE,
  'CodexAcpView: a switch response must not be discarded wholesale (round-r8 follow-up P2: the code-lane consumers ignored persist_error)',
);
assert.match(
  codexView,
  /switchOutcome && switchOutcome\.persist_error/,
  'CodexAcpView: performNativeModeSwitch must consult persist_error on the outcome (round-r8 follow-up P2)',
);
assert.match(
  codexView,
  /modeOutcome && modeOutcome\.persist_error/,
  'CodexAcpView: persistNativeDraftControls must consult persist_error on the outcome (round-r8 follow-up P2)',
);
assert.match(
  codexView,
  /codexCopy\.modePersistFailed \+ /,
  'CodexAcpView: a persist failure must surface the unsaved note (round-r8 follow-up P2)',
);

// Behavioral check (the follow-up P2's execution-level repro shape): the
// web lane's setSessionMode executed with the real production function text
// must apply the INNER state (Plan stays Plan, the ask display is not
// reset) and surface the durability note — not the envelope, whose
// undefined `mode` used to collapse the chip to Auto.
function extractFunction(source, name) {
  const start = source.indexOf(`async function ${name}(`);
  assert.ok(start !== -1, `${name} not found in the web bridge source`);
  let index = source.indexOf('{', start);
  let depth = 0;
  let quote = null;
  let escaped = false;
  let lineComment = false;
  let blockComment = false;
  for (; index < source.length; index += 1) {
    const char = source[index];
    const next = source[index + 1];
    if (lineComment) { if (char === '\n') lineComment = false; continue; }
    if (blockComment) { if (char === '*' && next === '/') { blockComment = false; index += 1; } continue; }
    if (quote) {
      if (escaped) { escaped = false; continue; }
      if (char === '\\') { escaped = true; continue; }
      if (char === quote) quote = null;
      continue;
    }
    if (char === '/' && next === '/') { lineComment = true; index += 1; continue; }
    if (char === '/' && next === '*') { blockComment = true; index += 1; continue; }
    if (char === '"' || char === "'" || char === '`') { quote = char; continue; }
    if (char === '{') depth += 1;
    if (char === '}') { depth -= 1; if (depth === 0) return source.slice(start, index + 1); }
  }
  throw new Error(`${name}: unbalanced braces`);
}
{
  const fnText = extractFunction(webBridge, 'setSessionMode');
  const applied = [];
  const notes = [];
  const sandbox = {
    state: { activeSessionId: 'session-a' },
    invoke: async () => ({ state: { mode: 'plan', askOnGuardrail: false, multiAgent: false }, persist_error: 'persist boom' }),
    applyAuthoritativeModeState: (sid, st) => applied.push({ sid, st }),
    addSystemItemFor: (sid, text) => notes.push(text),
    bt: key => key,
    notify: () => {},
    // The shared per-lane closure accessor (the dispatch-sequence fence
    // lives there): the sandbox stubs the members the switch paths touch.
    runSyncOnSession: (sid, fn) => fn(),
    pinvouSharedweb: () => ({
      beginModeSwitchAttempt: () => 1,
      settleModeSwitchSuccess: () => true,
      handleModeSwitchFailure: async () => {},
    }),
  };
  vm.runInNewContext(`${fnText}\nsetSessionMode(undefined, 'plan');`, sandbox);
  await Promise.resolve();
  await new Promise(resolve => {
    setImmediate(resolve);
  });
  assert.equal(applied.length, 1, 'the switch must apply exactly one authoritative state');
  assert.equal(applied[0].st && applied[0].st.mode, 'plan', 'the envelope must be unwrapped: the applied mode is the inner Plan, not Auto');
  assert.equal(applied[0].st && applied[0].st.askOnGuardrail, false, 'the ask display must not be reset to its default');
  assert.equal(notes.length, 1, 'the durability note must surface');
  assert.ok(notes[0].includes('modePersistFailed') && notes[0].includes('persist boom'), 'the note carries the copy key and the persist cause');
}
{
  // Success encoding of the same envelope (round-16 review): `{state, …}`
  // WITHOUT persist_error is the clean-success shape — the inner state
  // applies and NO durability note fires. Every runtime fixture above this
  // block drives the error half or the legacy bare shape, so the
  // absent-persist_error arm (the PR's central wire contract on its happy
  // path) was unpinned: an implementation that inverted the truthiness test
  // (treating the absent field as a failure) would still pass the error
  // fixture while flash-failing every clean switch.
  const fnText = extractFunction(webBridge, 'setSessionMode');
  const applied = [];
  const notes = [];
  const sandbox = {
    state: { activeSessionId: 'session-a' },
    invoke: async () => ({ state: { mode: 'yolo', askOnGuardrail: true, multiAgent: false } }),
    applyAuthoritativeModeState: (sid, st) => applied.push({ sid, st }),
    addSystemItemFor: (sid, text) => notes.push(text),
    bt: key => key,
    notify: () => {},
    runSyncOnSession: (sid, fn) => fn(),
    pinvouSharedweb: () => ({
      beginModeSwitchAttempt: () => 1,
      settleModeSwitchSuccess: () => true,
      handleModeSwitchFailure: async () => {},
    }),
  };
  vm.runInNewContext(`${fnText}\nsetSessionMode(undefined, 'yolo');`, sandbox);
  await Promise.resolve();
  await new Promise(resolve => {
    setImmediate(resolve);
  });
  assert.equal(applied.length, 1, 'the clean envelope must apply exactly one authoritative state');
  assert.equal(applied[0].st && applied[0].st.mode, 'yolo', 'the inner Yolo state applies');
  assert.equal(notes.length, 0, 'an envelope without persist_error must NOT emit a durability note');
}


// The bridge layer must not retain any argument-less exitPlanToYolo call (void or await).
for (const [label, bridgeSrc] of [['tauri interaction.js', tauriInteraction], ['web bridge.js', webBridge]]) {
  assert.doesNotMatch(
    bridgeSrc,
    /(?<!\w)exitPlanToYolo\(\s*\)/,
    `${label} must not call exitPlanToYolo without an explicit target session (#445 R9 MAJOR 1)`,
  );
}

// The bridge's planStuckGo must accept an explicit target session and target
// the yolo exit at the same adjudicated sid. The tauri lane invokes
// exit_plan_to_yolo directly (the shared exitPlanToYolo wrapper swallows
// failures internally, and planStuckGo's commit-marking needs the rejection
// to keep the card actionable); the web lane still routes through the
// wrapper. Either shape must carry the captured sid.
for (const [label, bridgeSrc] of [['tauri interaction.js', tauriInteraction], ['web bridge.js', webBridge]]) {
  assert.match(
    bridgeSrc,
    /async function planStuckGo\(itemId, targetSessionId\)/,
    `${label} planStuckGo must accept the adjudicated session id`,
  );
  const body = bridgeSrc.slice(bridgeSrc.indexOf('async function planStuckGo'), bridgeSrc.indexOf('async function planStuckGo') + 3200);
  assert.match(
    body,
    /await (exitPlanToYolo\(sid\)|invoke\("exit_plan_to_yolo", \{ sessionId: sid \}\))/,
    `${label} planStuckGo must target exitPlanToYolo at the adjudicated sid`,
  );
}

// ChatView side: the plan card's Go must go through the gated handler and record
// the planStuckGo action; after confirmation it dispatches the recorded action
// with the captured sid.
assert.match(
  src,
  /<PlanStuckCard item=\{item\} t=\{t\} onGo=\{onPlanStuckGo\} \/>/,
  'the plan-stuck card must render through the gate-handler prop',
);
assert.match(
  src,
  /onPlanStuckGo=\{handlePlanStuckGo\}/,
  'ChatBubble must receive the gate handler for the plan-stuck card',
);
assert.match(
  src,
  /chatYoloGateAllows\(gateSid, \{ kind: 'planStuckGo', itemId \}\)/,
  'the Go path must pass its pending action explicitly to the gate (no preset/default-fill race)',
);
assert.match(
  src,
  /bridge\.interaction\.planStuckGo\(actionAtConfirm\.itemId, sidAtConfirm\)/,
  'confirmation must dispatch planStuckGo with the pre-await captured sid (round-8 R8-1)',
);
assert.match(
  src,
  /useEffect\(\(\) => \{\s*\n(?:[^\n]*\n){0,3}?\s*pendingChatYoloDialogGenRef\.current \+= 1;\s*\n\s*pendingChatYoloSwitchSidRef\.current = null;\s*\n\s*pendingChatYoloActionRef\.current = null;/,
  'session switch must clear the pending action',
);

// ── Review P2: canceling the confirm must dispose the pending action ─────────
// The cancel callback used to only close the dialog, leaving the captured
// pendingChatYoloActionRef (e.g. { kind: 'planStuckGo', itemId }) in place.
// Within the same session the gate later fills the action only when it is
// empty (`if (!pendingChatYoloActionRef.current)`), so a subsequent
// mode-only Yolo entry re-opened the card on top of the stale action and
// confirming executed the CANCELED continuation: the plan card got marked
// handled and its continue command sent even though the user had canceled.
// Same-session scope: the session-switch effect cannot be relied on (it only
// fires on activeSessionId changes). Negative-first: on the unfixed source
// this match fails (onCancel closes the dialog only); the fresh-confirm pins
// above double as the negative control that a non-canceled Yolo confirm still
// dispatches its own action.
assert.match(
  src,
  /onCancel=\{\(\) => \{\n(?:[^\n]*\n){0,20}?\s*pendingChatYoloSwitchSidRef\.current = null;\s*\n\s*pendingChatYoloActionRef\.current = null;\s*\n\s*setChatYoloConfirmError\(''\);\s*\n\s*setPendingChatYoloSwitch\(false\);\s*\n\s*\}\}/,
  'canceling the YOLO confirm must dispose the pending action AND the stale confirm error (round-5 review; not just close the dialog)',
);
assert.doesNotMatch(
  src,
  /onCancel=\{\(\) => setPendingChatYoloSwitch\(false\)\}/,
  'the cancel-only dialog close must not come back (stale pending action rider)',
);

// ── 评审 P2：Web 面的 Auto→Yolo 逃生 ──────────────────────────────────────
// Web 桥此前缺 setSessionMode，ChatView 的存在性守卫让 Auto 会话的 Yolo
// 动作在 Web 静默无操作（发送门把浏览器用户锁死在 Auto 档）。运行时行为
// 由 web_bridge_domain_contract.test.mjs 钉；这里钉两侧源码契约：
// 12. Web 桥的 setSessionMode 必须镜像桌面契约：entry 捕获 sid（显式裁决
//     sid 优先）、统一 set_session_mode invoke、权威 modeState 写回、无
//     sid 纯 no-op（composer-controls 的兜底 setSessionMode(null,'auto')
//     在 Web 不得变成可达的进入-Auto 写入）。
const webSetSessionMode = webBridge.slice(
  webBridge.indexOf('async function setSessionMode'),
  webBridge.indexOf('async function setSessionMode') + 1700,
);
assert.match(
  webSetSessionMode,
  /await invoke\("set_session_mode", args\)/,
  'web setSessionMode must invoke the unified set_session_mode command',
);
assert.match(
  webSetSessionMode,
  /if \(!pinvouSharedweb\(\)\.settleModeSwitchSuccess\(sid, switchAttempt\)\) \{ notify\(\); return; \}\s*\n\s*const st = outcome && outcome\.state \? outcome\.state : outcome;\s*\n\s*applyAuthoritativeModeState\(sid, st\)/,
  'web setSessionMode must settle through the acceptance gate, then converge through the authoritative modeState write-back',
);
assert.match(
  webSetSessionMode.slice(0, webSetSessionMode.indexOf('try {')),
  /if \(!sid\) return;/,
  'web setSessionMode must no-op without a session id before any invoke',
);
// 13. ChatView：进入 Auto 仍显式挡 Web（Web 门面不导出 decideApproval——
//     审批卡无浏览器决策面；注意决定命令本身在 access-policy 白名单是前向
//     兼容登记，挡的是门面导出），Auto→Yolo 走同一命令、在 Web 可达。
const webAutoEntry = src.slice(
  src.indexOf("if (target === 'auto') {"),
  src.indexOf("if (target !== 'yolo') return;"),
);
assert.match(
  webAutoEntry,
  /if \(isWeb \|\| typeof bridge\.interaction\.setSessionMode !== 'function'\) return;/,
  'entering Auto must stay blocked on the web surface (approval cards have no web decision face)',
);
assert.match(
  src,
  /await bridge\.interaction\.setSessionMode\(gateSid, 'yolo'\)/,
  'Auto→Yolo must route through the unified set_session_mode with the adjudicated sid',
);
// 14. round-19 M1 (fresh review): the web draft arm must refuse Auto too, and
//     the chip's Auto row must gray on web in BOTH states. The draft row
//     previously stayed enabled while the dispatch silently swallowed the
//     click (chat lane) or staged the lane-global default to auto (codex
//     lane, M1 proper), materializing every future web session into the
//     Auto dead end the materialized arm already refuses.
assert.match(
  src,
  /if \(target === 'auto' && isWeb\) return;\s*\n\s*\/\/ Pass the draft dispatch explicitly/,
  'web draft arm must refuse Auto before setDraftMode (the lane-global default would flip to auto)',
);
assert.match(
  src,
  /autoRowDisabled=\{!!isWeb\}/,
  'chip Auto row must gray on web in draft and materialized states alike',
);

// ── Round-8 R8-1: the async confirm must own its dialog identity ────────────
// The save round-trip (`await confirmCodeYolo()`) is the window where the
// user can switch sessions, cancel, or open another confirm. The unfixed body
// re-read the shared mutable refs AFTER the await; a superseded confirmation
// then passed the live-active guard on the NEW session's state and dispatched
// the newer dialog's not-yet-confirmed planStuckGo. The fix captures
// (generation, sid, action) before the await, bumps the generation at every
// invalidation point (gate open / cancel / session switch), and discards a
// superseded outcome without touching the shared refs, flag, or error state.
// Negative-first: on the unfixed source the capture pin and the no-reread pin
// both fail.
assert.match(
  src,
  /const genAtConfirm = pendingChatYoloDialogGenRef\.current;\s*\n\s*const sidAtConfirm = pendingChatYoloSwitchSidRef\.current;\s*\n\s*const actionAtConfirm = pendingChatYoloActionRef\.current;\s*\n\s*try \{\s*\n\s*await bridge\.interaction\.confirmCodeYolo\(\);/,
  'the confirm must capture (gen, sid, action) before its save round-trip',
);
assert.doesNotMatch(
  src,
  /const action = pendingChatYoloActionRef\.current;/,
  'the confirm must not re-read the shared action ref after the await (capture before the await instead)',
);
assert.match(
  src,
  /await bridge\.interaction\.confirmCodeYolo\(\);[\s\S]{0,240}if \(pendingChatYoloDialogGenRef\.current !== genAtConfirm\) \{[\s\S]{0,420}?return;/,
  'a superseded confirm outcome must be discarded on the post-await generation check',
);
assert.match(
  src,
  /if \(needsYoloConfirmation\(prefs\)\) \{[\s\S]{0,240}pendingChatYoloDialogGenRef\.current \+= 1;/,
  'gate open must bump the dialog generation (a new dialog owns the shared refs)',
);
assert.match(
  src,
  /onCancel=\{\(\) => \{[\s\S]{0,1400}?pendingChatYoloDialogGenRef\.current \+= 1;[\s\S]{0,300}?pendingChatYoloSwitchSidRef\.current = null;[\s\S]{0,200}?pendingChatYoloActionRef\.current = null;/,
  'cancel must bump the generation and dispose the captured action',
);
assert.match(
  src,
  /useEffect\(\(\) => \{\s*\n(?:[^\n]*\n){0,4}?[^\n]*R8-1[^\n]*\n\s*pendingChatYoloDialogGenRef\.current \+= 1;\s*\n\s*pendingChatYoloSwitchSidRef\.current = null;/,
  'the session-switch effect must bump the generation before nulling the refs',
);
// Dispatch-origin discipline: the confirm dispatches the SAME command family
// the click came from (Plan→Yolo exit / Auto→Yolo set_session_mode / draft
// lane default) using the CAPTURED values, never the post-await refs.
// Round-9 review fix: the action is an explicit gate parameter assigned
// unconditionally — the old caller-side preset + `if (!ref.current)`
// default-fill raced a gen-matched in-flight confirm whose success path
// nulled the ref between preset and fill, arming the NEW dialog with the
// bare `{ kind: 'modeChip' }` default (no `via`) whose confirm then fell
// into the exitPlanToYolo branch.
assert.match(
  src,
  /async function chatYoloGateAllows\(gateSid, action\)/,
  'the gate must take the continue-action as an explicit parameter',
);
assert.match(
  src,
  /pendingChatYoloSwitchSidRef\.current = gateSid;[\s\S]{0,200}?pendingChatYoloActionRef\.current = action;\s*\n\s*setPendingChatYoloSwitch\(true\);/,
  'gate open must assign the caller-passed action unconditionally before opening the card',
);
assert.doesNotMatch(
  src,
  /if \(!pendingChatYoloActionRef\.current\)/,
  'the default-fill must not come back (a nulled ref mid-race armed the new dialog with the bare default)',
);
assert.match(
  src,
  /chatYoloGateAllows\(gateSid, \{ kind: 'modeChip', via: isPlan \? 'exitPlanToYolo' : 'sessionMode' \}\)/,
  'the chip path must pass its dispatch origin explicitly to the gate',
);
assert.match(
  src,
  /chatYoloGateAllows\(null, \{ kind: 'modeChip', via: 'draftMode' \}\)/,
  'the unbound draft path must pass the draft dispatch origin explicitly to the gate',
);
assert.match(
  src,
  /else if \(actionAtConfirm && actionAtConfirm\.via === 'sessionMode'\) \{\s*\n\s*await bridge\.interaction\.setSessionMode\(sidAtConfirm, 'yolo'\);/,
  'the confirm must honor the captured origin (session-mode entries via set_session_mode)',
);
assert.match(
  src,
  /else if \(actionAtConfirm && actionAtConfirm\.via === 'draftMode'\) \{\s*\n\s*await bridge\.interaction\.setDraftMode\('yolo'\);/,
  'the confirm must honor the captured origin (draft entries via setDraftMode)',
);
assert.match(
  src,
  /if \(pendingChatYoloDialogGenRef\.current === genAtConfirm\) \{\s*\n\s*setChatYoloConfirmError\(/,
  'the failure path must gate its error write on the generation (no painting a newer dialog)',
);

// ── round-10: malformed/missing-mode display fallback must stay "auto" ─────────
// The widest mode is the worst-direction lie: a missing or malformed `mode`
// on an authoritative payload must display the conservative lane default,
// never Yolo (round-8 L7-4 adopted this on the tauri lane; the round-10
// review caught the web lane still carrying "yolo" fallbacks and three test
// mocks encoding the pre-fix shape). These pins make a silent revert red in
// whichever lane it lands. (Scheduled-task run-as-Yolo wire inputs and the
// explicit draft `setDraftMode('yolo')` route are intentional Yolo literals
// and are deliberately NOT banned.)
const bridgeDir = path.join(here, '..', 'src', 'platform');
const fpTauriBridge = fs.readFileSync(path.join(bridgeDir, 'tauri', 'bridge.js'), 'utf8').replace(/\r\n/g, '\n');
const fpTauriInteraction = fs.readFileSync(path.join(bridgeDir, 'tauri', 'bridge', 'interaction.js'), 'utf8').replace(/\r\n/g, '\n');
const fpWebBridge = fs.readFileSync(path.join(bridgeDir, 'web', 'bridge.js'), 'utf8').replace(/\r\n/g, '\n');
const fpSharedHelpers = fs.readFileSync(path.join(here, '..', 'src', 'shared', 'bridge-shared-helpers.js'), 'utf8').replace(/\r\n/g, '\n');

// tauri: authoritative convergence + read fallbacks.
assert.match(fpTauriBridge, /mode: \["plan", "auto", "yolo"\]\.includes\(st\.mode\) \? st\.mode : null/,
  'tauri authoritative fallback must leave a missing mode unconfirmed');
assert.doesNotMatch(fpTauriBridge, /st\.mode \|\| "yolo"/,
  'tauri authoritative fallback must never fall back to yolo');
assert.match(fpTauriBridge, /modeState: \{ mode: "auto" \}/,
  'tauri freshBuffer must initialize the generic default as auto');
assert.match(fpTauriInteraction, /mode: \["plan", "auto", "yolo"\]\.includes\(ms\.mode\) \? ms\.mode : null/,
  'tauri interaction read failure must leave active mode unconfirmed');
assert.doesNotMatch(fpTauriInteraction, /ms\.mode \|\| "yolo"/,
  'tauri interaction read fallback must never fall back to yolo');
assert.match(fpTauriInteraction, /state\.modeState = \{ \.\.\.state\.modeState, mode: null \}/,
  'tauri interaction failed read clears only the unconfirmed mode');

// web: bootstrap restore, syncModeState catch, mapModeState, authoritative convergence.
assert.match(fpWebBridge, /state\.modeState = mapModeState\(mode\.ok \? mode\.value : null\)/,
  'web bootstrap must use the authoritative mapper for unknown modes');
assert.match(fpWebBridge, /function confirmedWebMode\(mode\) \{\s*return \["plan", "auto", "yolo"\]\.includes\(mode\) \? mode : null;/,
  'web mode mapper must leave an unknown mode unconfirmed');
assert.match(fpWebBridge, /mode: confirmedWebMode\(ms\?\.mode\)/,
  'web read must use the authoritative mode mapper');
assert.match(fpWebBridge, /mode: confirmedWebMode\(st\.mode\)/,
  'web authoritative events must use the same mode mapper');
assert.doesNotMatch(fpWebBridge, /\(ms && ms\.mode\) \|\| "yolo"/,
  'web mapModeState fallback must never fall back to yolo');
assert.doesNotMatch(fpWebBridge, /st\.mode \|\| "yolo"/,
  'web authoritative convergence fallback must never fall back to yolo');

// The shared default remains auto for legacy callers; desktop sessions
// start with an unconfirmed mode until native hydration completes.
const fpTauriSessions = fs.readFileSync(path.join(bridgeDir, 'tauri', 'bridge', 'sessions.js'), 'utf8');
assert.match(fpSharedHelpers, /initialSessionMode = "auto"/,
  'shared freshBuffer generic default must remain auto');
assert.match(fpSharedHelpers, /modeState: \{ mode: initialSessionMode \}/,
  'shared freshBuffer must apply the lane initial mode');
assert.match(fpTauriSessions, /create\("tauriSessions", \{ initialSessionMode: null,/,
  'desktop session buffers must wait for native mode hydration');

// ── round-11: pin gaps closed by the fresh-review mutation probes ──────────────
// 1) tauri unbound-draft landing fallback: flipping `boundDraft ? "plan" : "auto"`
//    to "yolo" kept the whole node battery green (round-11 mutation probe) — the
//    display-fallback pins above cover only the malformed-payload arms, not this
//    lane-default arm of the same conservative-posture surface.
assert.match(
  fpTauriBridge,
  /return \{ mode: d \|\| \(boundDraft \? "plan" : "auto"\), multiAgent: false \};/,
  'tauri unbound-draft fallback must land on the conservative auto default',
);
// 2) ChatView confirm latch: the stale-state early return must release the ref —
//    a click landing between the previous attempt's finally (sync ref release)
//    and the queued state commit otherwise latches it true with nothing left to
//    clear the button (dead confirm until remount).
assert.match(
  src,
  /if \(chatYoloConfirmBusy\) \{[\s\S]{0,600}?chatYoloConfirmBusyRef\.current = false;\s*\n\s*return;\s*\n\s*\}/,
  'the confirm latch must be released on the stale-state arm (dead-button guard)',
);
// 3) web mode-defaults epoch discipline (round-10 parity code; the round-11
//    review found no pin drove it — deleting either guard kept the suite green;
//    the runtime regressions cover the tauri harness only). Pin the entry bump
//    and both epoch validations: defaults write + draft display arm.
assert.match(
  fpWebBridge,
  /async function setDraftMode\(target\) \{[\s\S]{0,600}?modeDefaultsEpoch \+= 1;\s*\n\s*const lane = state\.modeLane === "code" \? "code" : "work";[\s\S]{0,300}?await invoke\("set_mode_default", \{ lane, mode: target \}\);/,
  'web setDraftMode must bump the epoch at entry before the write await (invalidates in-flight defaults reads)',
);
assert.match(
  fpWebBridge,
  /async function refreshModeDefaults\(\) \{[\s\S]{0,160}?const epochAtRead = \+\+modeDefaultsEpoch;[\s\S]{0,200}?epochAtRead === modeDefaultsEpoch\) state\.modeDefaults = defaults;/,
  'web refreshModeDefaults must validate the epoch before writing defaults',
);
assert.match(
  fpWebBridge,
  /if \(!state\.activeSessionId && epochAtRead === modeDefaultsEpoch\) \{\s*\n\s*state\.modeState = currentDraftModeState\(\);/,
  'web draft display arm must be gated on the captured epoch',
);

console.log('chat_yolo_gate_session_scope: ok (incl. bridge-layer no-arg ban + fallback-posture pins)');

// ── Round-34 review M4: 门要有 liveness 行为测试（放行路径必须真的放行）──
// 上面的源钉只证明「门存在且形状正确」，不证明「允许时真的放行」：两个独立
// 的锁死突变（门内一律拒绝；chip-switch 的 await 之后一律拒绝）都让全文件
// 绿灯通过——全库也无任何行为覆盖执行 ChatView 的放行路径。这里把三个真实
// 函数体（resolveBindingForGate / chatYoloGateAllows / handleModeChipSwitch）
// 从 ChatView.jsx 按锚点提取，放进 VM 上下文（自由标识符全部打桩，
// needsYoloConfirmation 与哨兵值用真实模块），断言：
//   S1 门级放行：已确认 prefs → 门返回 true（杀「一律拒绝」突变）；
//   S2 端到端放行：confirmed prefs 下 chip 切 Yolo → 命令以 adjudicated sid
//      发出（Auto→set_session_mode；Plan→exit_plan_to_yolo）（杀「await 后
//      一律拒绝」突变）；
//   S3 卡片方向：未确认 → 开卡（refs 置位 + 代际自增）并返回 false，不发命令；
//   S4 失败关闭方向：await 途中切走 → 返回 false，命令不得发出（行为化钉
//      post-await staleness 复查，删除复查的 fail-open 突变也红）。
function extractGateFunction(source, signature) {
  const start = source.indexOf(signature);
  assert.notStrictEqual(start, -1, `${signature} must exist in ChatView`);
  const open = source.indexOf('{', start + signature.length - 1);
  assert.notStrictEqual(open, -1, `${signature} must have a body`);
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    const ch = source[i];
    if (ch === '{') depth += 1;
    else if (ch === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(start, i + 1);
    }
  }
  assert.fail(`${signature} body must close`);
}

function bootGateHarness() {
  const invocations = [];
  let prefs = { yolo_confirmed: true, last_mode: 'plan' };
  const refs = {
    activeSessionIdRef: { current: 'chat-a' },
    pendingChatYoloDialogGenRef: { current: 0 },
    pendingChatYoloSwitchSidRef: { current: null },
    pendingChatYoloActionRef: { current: null },
    bindingSidRef: { current: null },
    workspaceBindingCacheRef: { current: Object.create(null) },
    workspaceBindingEpochRef: { current: 0 },
  };
  let cardOpened = 0;
  let bindingResolve = null;
  const sandbox = {
    bridge: {
      available: true,
      interaction: {
        getCodePermissionPrefs: () => Promise.resolve(prefs),
        setSessionMode: (sid, mode) => { invocations.push({ cmd: 'set_session_mode', sid, mode }); return Promise.resolve({}); },
        exitPlanToYolo: (sid) => { invocations.push({ cmd: 'exit_plan_to_yolo', sid }); return Promise.resolve({}); },
        setPlanModeNext: () => { invocations.push({ cmd: 'set_plan_mode_next' }); return Promise.resolve({}); },
        setDraftMode: (mode) => { invocations.push({ cmd: 'set_draft_mode', mode }); return Promise.resolve({}); },
      },
      sessions: {
        // Deferred: the host resolves it, so the staleness scenarios can
        // switch the active session mid-await deterministically.
        getSessionWorkspaceBinding: () => new Promise(resolve => { bindingResolve = resolve; }),
      },
    },
    activeSessionId: 'chat-a',
    isWeb: false,
    sessionWorkspaceBinding: null,
    needsYoloConfirmation,
    CHAT_YOLO_GATE_UNKNOWN_BINDING,
    setPendingChatYoloSwitch: () => { cardOpened += 1; },
    setSessionWorkspaceBinding: () => {},
    ...refs,
    invocations,
  };
  const context = vm.createContext(sandbox);
  const script = [
    extractGateFunction(src, 'async function resolveBindingForGate(sid)'),
    extractGateFunction(src, 'async function chatYoloGateAllows(gateSid, action)'),
    extractGateFunction(src, 'async function handleModeChipSwitch(target, { isPlan, reconfirm } = {})'),
    'globalThis.__gate = { chatYoloGateAllows, handleModeChipSwitch };',
  ].join('\n');
  vm.runInContext(script, context, { filename: 'ChatView.jsx#yolo-gate' });
  return {
    gate: sandbox.__gate,
    invocations,
    cardOpenedWasCalled: () => cardOpened,
    refs,
    setPrefs(next) { prefs = next; },
    releaseBinding(binding) { const r = bindingResolve; bindingResolve = null; r(binding); },
  };
}

async function gateLivenessScenarios() {
  // S1 门级放行：已确认 prefs（needsYoloConfirmation=false）→ true，不开卡。
  {
    const rt = bootGateHarness();
    const pending = rt.gate.chatYoloGateAllows('chat-a', { kind: 'modeChip', via: 'sessionMode' });
    rt.releaseBinding(null);
    const verdict = await pending;
    assert.equal(verdict, true, 'confirmed prefs 下门必须放行（liveness：锁死突变在此红）');
    assert.equal(rt.cardOpenedWasCalled(), 0, '放行路径不得开确认卡');
    assert.equal(rt.invocations.length, 0, '门自身不发命令');
  }

  // S2 端到端放行：Auto→Yolo 走 set_session_mode(adjudicated sid)；Plan→Yolo
  // 走 exit_plan_to_yolo(adjudicated sid)。任何「await 后一律拒绝」的突变都
  // 使命令不发 → 红。
  {
    const rt = bootGateHarness();
    const pending = rt.gate.handleModeChipSwitch('yolo', { isPlan: false });
    rt.releaseBinding(null);
    await pending;
    assert.deepEqual(rt.invocations, [{ cmd: 'set_session_mode', sid: 'chat-a', mode: 'yolo' }],
      'confirmed prefs 下 Auto→Yolo 必须以 adjudicated sid 发出 set_session_mode');
  }
  {
    const rt = bootGateHarness();
    const pending = rt.gate.handleModeChipSwitch('yolo', { isPlan: true });
    rt.releaseBinding(null);
    await pending;
    assert.deepEqual(rt.invocations, [{ cmd: 'exit_plan_to_yolo', sid: 'chat-a' }],
      'confirmed prefs 下 Plan→Yolo 必须以 adjudicated sid 发出 exit_plan_to_yolo');
  }

  // S3 卡片方向：未确认 → 开卡、refs 置位、代际自增、返回 false，不发命令。
  {
    const rt = bootGateHarness();
    rt.setPrefs({ yolo_confirmed: false });
    const genBefore = rt.refs.pendingChatYoloDialogGenRef.current;
    const action = { kind: 'modeChip', via: 'sessionMode' };
    const pending = rt.gate.chatYoloGateAllows('chat-a', action);
    rt.releaseBinding(null);
    const verdict = await pending;
    assert.equal(verdict, false, '未确认 prefs 必须开卡并拒绝本次点击');
    assert.equal(rt.cardOpenedWasCalled(), 1, '确认卡打开一次');
    assert.equal(rt.refs.pendingChatYoloSwitchSidRef.current, 'chat-a', '卡持有点击时会话');
    assert.equal(rt.refs.pendingChatYoloActionRef.current === action, true, '卡持有调用方动作');
    assert.notEqual(rt.refs.pendingChatYoloDialogGenRef.current, genBefore, '开卡自增代际');
    assert.equal(rt.invocations.length, 0, '开卡路径不得发命令');
  }

  // S4 失败关闭：binding 查询在途时用户切走 → 返回 false，命令不得发出
  // （行为化钉 post-await staleness 复查；删除复查的 fail-open 突变在此红）。
  {
    const rt = bootGateHarness();
    const pending = rt.gate.handleModeChipSwitch('yolo', { isPlan: false });
    rt.refs.activeSessionIdRef.current = 'chat-b'; // 在途窗口内切走
    rt.releaseBinding(null);
    await pending;
    assert.equal(rt.invocations.length, 0, '切走后原点击的命令不得发出（fail-closed）');
  }
}

await gateLivenessScenarios();
console.log('chat_yolo_gate liveness: ok (allow path executes — round-34 M4 lockout mutants killed)');
